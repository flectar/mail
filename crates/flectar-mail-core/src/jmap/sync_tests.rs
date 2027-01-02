use super::*;
use crate::accounts::credentials::{
    self, CredentialStoreHandle, DevelopmentFileCredentialStore, Slot,
};
use crate::config::Paths;
use crate::db::Db;
use crate::models::{ActionKind, ActionParams, MailHistory};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

fn email(id: &str, thread: &str) -> Value {
    json!({
        "id": id, "blobId": format!("blob-{id}"), "threadId": thread,
        "mailboxIds": {"inbox-remote": true}, "keywords": {},
        "size": 100, "receivedAt": "2026-10-08T12:00:00Z",
        "messageId": [format!("{id}@mail.example")],
        "from": [{"name": "Sender", "email": "sender@mail.example"}],
        "to": [{"name": "Reader", "email": "reader@mail.example"}],
        "subject": "Conversation", "hasAttachment": false,
        "attachments": [], "preview": "Example message"
    })
}

fn open_context(dir: &std::path::Path) -> SyncCtx {
    let db = Db::open(&dir.join("mail.db")).unwrap();
    let credentials: CredentialStoreHandle = Arc::new(DevelopmentFileCredentialStore::new(
        dir.join("credentials.json"),
    ));
    SyncCtx::for_tests(
        db,
        Db::deferred_calendar(dir.join("calendar.db")),
        Arc::new(Paths::for_tests(dir)),
        credentials,
    )
}

async fn fixture() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let dir = tempfile::tempdir().unwrap();
    let ctx = open_context(dir.path());
    let config = jmap_account(&ctx).await;
    (dir, ctx, config)
}

/// Adds the account of [`fixture`].
async fn jmap_account(ctx: &SyncCtx) -> AccountConfig {
    let mut config = ctx
        .db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            conn.execute("UPDATE accounts SET mail_protocol='jmap' WHERE id=1", [])?;
            conn.execute("UPDATE folders SET jmap_id='inbox-remote' WHERE id=1", [])?;
            Ok(repo::accounts::get_config(conn, 1)?.unwrap())
        })
        .await
        .unwrap();
    change_history(ctx, MailHistory::All).await;
    config.settings.mail_history = MailHistory::All;
    config
}

/// Stores another mail history for the account, as
/// `Core::set_account_mail_history` does.
async fn change_history(ctx: &SyncCtx, history: MailHistory) {
    ctx.db
        .write(move |conn| {
            let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
            settings.mail_history = history;
            repo::accounts::set_settings(conn, 1, &settings)?;
            conn.execute("UPDATE jmap_sync_state SET email_state = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn seed_snoozed_thread(ctx: &SyncCtx, wake_at: i64) -> i64 {
    ctx.db
        .write(move |conn| {
            let (thread, message) = crate::db::testutil::seed_message(
                conn,
                "sender@mail.example",
                "Conversation",
                false,
            );
            conn.execute(
                "UPDATE threads SET jmap_id='remote-conversation' WHERE id=?1",
                [thread],
            )?;
            repo::messages::set_jmap_remote(conn, message, "old-message", Some("blob-old"))?;
            repo::snoozes::set(conn, thread, 1, wake_at, Some(1))?;
            // Keep a higher local id so deleting/recreating the conversation
            // cannot accidentally reuse its original id in the test.
            repo::threads::create_jmap(conn, 1, "other-conversation", "other")?;
            conn.execute(
                "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(1,'state-0')",
                [],
            )?;
            Ok(thread)
        })
        .await
        .unwrap()
}

async fn snoozed_thread(ctx: &SyncCtx) -> (Option<i64>, Option<i64>) {
    ctx.db
        .read(|conn| {
            let thread = repo::threads::by_jmap_id(conn, 1, "remote-conversation")?;
            let wake = match thread {
                Some(thread) => conn
                    .query_row(
                        "SELECT wake_at FROM snoozes WHERE thread_id=?1",
                        [thread],
                        |r| r.get(0),
                    )
                    .optional()?,
                None => None,
            };
            Ok((thread, wake))
        })
        .await
        .unwrap()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DuringDelete {
    Quiet,
    Stale,
    Counts,
    Moved,
    Added,
    Busy,
}

/// A JMAP server answering from fixed data. Every connection is served on its
/// own task, and every method call is recorded.
struct MockJmap {
    mailboxes: Vec<Value>,
    /// Those that Mailbox/set made since the start.
    made_mailboxes: Arc<std::sync::Mutex<Vec<Value>>>,
    mailbox_revision: AtomicUsize,
    during_delete: DuringDelete,
    /// Mailbox/set makes none.
    refuse_mailboxes: bool,
    /// How many more times it can't make one right now.
    busy_mailboxes: Arc<AtomicUsize>,
    emails: Vec<Value>,
    changes: Option<Value>,
    /// What Mailbox/changes answers: its `created` and `updated` ids and
    /// `hasMoreChanges`, or an `error` type.
    mailbox_changes: Option<Value>,
    /// Email/get fails with serverFail while this id is requested and the
    /// flag is set.
    fail_on: Option<(&'static str, Arc<AtomicBool>)>,
    /// Ids Email/get reports as notFound.
    missing: Vec<&'static str>,
    max_objects_in_get: usize,
    /// The most changes a /set call takes, 500 when not given.
    max_objects_in_set: Option<usize>,
    /// The `maxConcurrentRequests` it says it takes.
    takes_at_once: usize,
    /// The requests it takes at once, whatever it says. Like Stalwart, it
    /// refuses any over that. A test may change it while the server runs.
    at_once: Arc<AtomicUsize>,
    /// It refuses the first request after one that cancels a submission.
    full_after_cancel: AtomicBool,
    /// The requests it is answering.
    answering: Arc<AtomicUsize>,
    /// How long to hold back the answer to a method call.
    delay: Option<fn(&str, &Value) -> Option<Duration>>,
    /// The longest the server holds a submission, in seconds.
    max_delayed_send: u64,
    /// The EmailSubmissions the server keeps.
    submissions: Arc<std::sync::Mutex<Vec<Value>>>,
    /// Emails Email/set marked `$seen`.
    seen: Arc<std::sync::Mutex<Vec<String>>>,
    /// Email/set answers as if it marked them, and doesn't.
    forget_seen: bool,
    /// What a download of these blobs returns; any other is a short message.
    blobs: Vec<(&'static str, &'static str)>,
    /// How long a download takes, in ten pieces.
    slow_downloads: Option<Duration>,
    /// Email/query refuses to search headers, as a server may (RFC 8621
    /// section 4.4.1).
    no_header_search: bool,
    /// Email/set refuses every update, naming a property of Email (RFC 8620
    /// section 5.3), which no other type has to know.
    refuse_updates: bool,
    /// Email/set refuses every update for now, as too many came (RFC 8620
    /// section 5.3).
    updates_too_fast: bool,
    /// Email/set changes nothing, as the account is read-only (RFC 8620
    /// section 5.3).
    read_only: bool,
    /// The next change by Email/set meets another one, which Stalwart turns
    /// down as `forbidden`.
    conflict: AtomicBool,
    /// A label this server refuses, with the error it gives.
    refuse_keyword: Option<(&'static str, &'static str)>,
    /// The drafts that Email/import made, for a server that keeps them, each
    /// a copy of the draft of [`with_draft`].
    imported: Option<Arc<std::sync::Mutex<Vec<Value>>>>,
    /// The answer to the next Email/import is lost.
    lose_import: Arc<AtomicBool>,
    /// The server takes no second Email with a Message-ID (RFC 8621 section
    /// 4.8). It takes the last by its id for the one that is there.
    one_per_message: bool,
    /// The uploads with a Message-ID that none of its Emails had at the start.
    own_ids: std::sync::Mutex<HashSet<String>>,
    /// It doesn't say which one is there, though it must.
    hides_existing: bool,
    /// Its search doesn't know the Emails that it took since the start.
    search_behind: bool,
    /// The server gets to an earlier Email/import, as Email `E-late`, only
    /// right before the next one.
    late_import: Arc<AtomicBool>,
    /// That one is a save of another device, not the import whose answer was
    /// lost.
    late_is_anothers: bool,
    /// It got to that one, which changed the state of its mail.
    late_arrived: AtomicBool,
    /// Mail arrives before each Email/import that names a state.
    never_rests: bool,
    /// Mail arrives between two pages of a mailbox, so the last Email of one
    /// is on the next again.
    pages_overlap: bool,
    /// Another device sends this Email right before each Email/import.
    sent_meanwhile: Option<&'static str>,
    /// Another app replaces `E1` with this Email and sends that, right before
    /// each Email/import.
    replaced_meanwhile: Option<&'static str>,
    /// Email/import takes no mail.
    refuse_imports: bool,
    /// EmailSubmission/set sends at once what it was asked to hold.
    ignore_holds: bool,
    /// Emails Email/set no longer finds to destroy, as another app destroyed
    /// them since Email/get read them.
    gone: Vec<&'static str>,
    /// Where the server keeps these Emails: the `mailboxIds` and `keywords`
    /// of each, as Email/get reports them and Email/set changes them. Null
    /// once destroyed.
    places: Arc<std::sync::Mutex<HashMap<String, Value>>>,
    /// The messages of its Emails by their blobs, which a test may add to.
    /// They go before `blobs`.
    originals: Arc<std::sync::Mutex<HashMap<String, String>>>,
    /// Each change to these, for a server that keeps track of them: what
    /// Email/changes tells then, in place of `changes`.
    mail_log: Option<MailLog>,
    /// Another app files this Email in this mailbox too, right before the
    /// first Email/set that destroys it.
    filed_meanwhile: Option<(&'static str, &'static str)>,
    /// The server gets to the submission of an earlier request only right
    /// before the next EmailSubmission/set, which asks for the same.
    submitted_meanwhile: Arc<AtomicBool>,
    /// The recipients it refuses once it took the submission, with its reply
    /// to each. It then says of every submission whom it goes to and what
    /// became of each (RFC 8621 section 7).
    refuse_recipients: Arc<std::sync::Mutex<Vec<(&'static str, &'static str)>>>,
    /// What EmailSubmission/get answers for a submission it has, in place of
    /// that.
    broken_look: Option<fn() -> std::result::Result<Value, Value>>,
    /// The connection ends at the next request that calls this method, which
    /// then changes nothing.
    cut_at: Arc<std::sync::Mutex<Option<&'static str>>>,
    /// The answers to requests that call this method are held back until a
    /// test ends that.
    holds: Arc<std::sync::Mutex<Option<&'static str>>>,
    /// The answer to the next request that calls this method is lost.
    loses: Arc<std::sync::Mutex<Option<&'static str>>>,
    /// EmailSubmission/get fails, until a test ends it.
    submissions_down: Arc<AtomicBool>,
    /// What goes wrong with every Email/set, until a test ends it.
    trouble: Arc<std::sync::Mutex<Option<Trouble>>>,
    /// Like Cyrus, only a submission's `onSuccessUpdateEmail` moves an Email
    /// into or out of the Scheduled mailbox: Email/set refuses to.
    guard_scheduled: bool,
    /// The contacts the server keeps, when it offers JMAP Contacts.
    contacts: Option<Arc<std::sync::Mutex<MockContacts>>>,
    /// The calendars the server keeps, when it offers JMAP Calendars.
    calendars: Option<Arc<std::sync::Mutex<MockCalendars>>>,
    /// Mail accounts the Session lists besides the user's, which a test may
    /// change while the server runs. The Session keeps its state, as Apache
    /// James's does.
    shared_accounts: Arc<std::sync::Mutex<serde_json::Map<String, Value>>>,
    /// While set, the Session isn't served.
    session_down: Arc<AtomicBool>,
    /// The state of the mailboxes.
    mailbox_state: &'static str,
    /// The account is someone else's, and shared with the user, whose own is
    /// `own-account`. The user can't send from it when it is `read_only`.
    shared: bool,
    /// Mailboxes the owner of a shared account keeps to themselves: nothing
    /// tells of them, nor that mail is in them.
    hidden: Vec<&'static str>,
    /// Like Stalwart, take uploads only into the user's own account.
    own_uploads_only: bool,
    /// What the owner of the shared account keeps to themselves of the data
    /// besides mail, `calendars` or `contacts`, whose methods it doesn't
    /// support then. A test may change it while the server runs.
    withheld: Arc<std::sync::Mutex<Vec<&'static str>>>,
    /// Like Cyrus, the Session leaves what is `withheld` out of the shared
    /// account. Stalwart's lists all the server has, whatever is shared.
    session_withholds: bool,
    /// While set, every method for the data besides mail fails, which tells
    /// nothing of it.
    data_down: Arc<AtomicBool>,
    /// The state of the Session, another one once something in it changes.
    session_state: Arc<std::sync::Mutex<&'static str>>,
    /// How the server tells who owns the shared account, if it does.
    owner: Option<Owner>,
    /// Who else shares something with the user, each by the account of
    /// theirs that the Session lists. A test may change it while the server
    /// runs.
    sharing: Sharing,
}

type Sharing = Arc<std::sync::Mutex<std::collections::BTreeMap<String, Someone>>>;

/// Someone who shares something with the user, in an account of theirs.
#[derive(Default)]
struct Someone {
    /// The account as the Session lists it.
    account: Value,
    /// Their principal, which the server has in the user's own account.
    principal: Option<Value>,
    /// The calendars they share. None when it's something else.
    calendars: Option<MockCalendars>,
    /// While set, the server can't say anything of their account.
    down: bool,
    /// While set, the server refuses requests for their account or their
    /// principal, as if too many came at once.
    limited: bool,
    /// While set, the connection breaks on those.
    lost: bool,
}

/// Whose an account is, by the address their calendars schedule for.
#[derive(Clone, Copy)]
enum Owner {
    /// Like Stalwart, the account names their principal, which Principal/get
    /// has in the user's own account.
    Principal(&'static str),
    /// Like Cyrus, the account has the address. It names a principal too,
    /// which Principal/get doesn't find.
    Session(&'static str),
}

const CONTACTS: &str = "urn:ietf:params:jmap:contacts";
const CALENDARS: &str = "urn:ietf:params:jmap:calendars";
const PRINCIPALS: &str = "urn:ietf:params:jmap:principals";

type MailLog = Arc<std::sync::Mutex<Vec<(String, Change)>>>;

/// What can go wrong with a change of mail.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Trouble {
    /// The server refuses it, as in a mailbox shared only to read.
    Refused,
    /// The server makes it, and its answer never arrives.
    AnswerLost,
    /// Another device changes mail at that moment, so the server refuses all
    /// of a call that has more than one change, as Stalwart does.
    Conflict,
    /// The same, but a change by itself comes too fast then.
    ConflictThenBusy,
}

impl Default for MockJmap {
    fn default() -> Self {
        Self {
            mailboxes: Vec::new(),
            made_mailboxes: Arc::default(),
            mailbox_revision: AtomicUsize::new(0),
            during_delete: DuringDelete::Quiet,
            refuse_mailboxes: false,
            busy_mailboxes: Arc::default(),
            emails: Vec::new(),
            changes: None,
            mailbox_changes: None,
            fail_on: None,
            missing: Vec::new(),
            // One Email/get object per page.
            max_objects_in_get: 1,
            max_objects_in_set: None,
            takes_at_once: 4,
            at_once: Arc::new(AtomicUsize::new(usize::MAX)),
            full_after_cancel: AtomicBool::new(false),
            answering: Arc::default(),
            delay: None,
            max_delayed_send: 0,
            submissions: Arc::new(std::sync::Mutex::new(Vec::new())),
            seen: Arc::default(),
            forget_seen: false,
            blobs: Vec::new(),
            slow_downloads: None,
            no_header_search: false,
            refuse_updates: false,
            updates_too_fast: false,
            read_only: false,
            conflict: AtomicBool::new(false),
            refuse_keyword: None,
            imported: None,
            lose_import: Arc::default(),
            one_per_message: false,
            own_ids: std::sync::Mutex::default(),
            hides_existing: false,
            search_behind: false,
            late_import: Arc::default(),
            late_is_anothers: false,
            late_arrived: AtomicBool::new(false),
            never_rests: false,
            pages_overlap: false,
            sent_meanwhile: None,
            replaced_meanwhile: None,
            refuse_imports: false,
            ignore_holds: false,
            gone: Vec::new(),
            places: Arc::default(),
            originals: Arc::default(),
            mail_log: None,
            filed_meanwhile: None,
            submitted_meanwhile: Arc::default(),
            refuse_recipients: Arc::default(),
            broken_look: None,
            cut_at: Arc::default(),
            holds: Arc::default(),
            loses: Arc::default(),
            submissions_down: Arc::default(),
            trouble: Arc::default(),
            guard_scheduled: false,
            contacts: None,
            calendars: None,
            shared_accounts: Arc::default(),
            session_down: Arc::default(),
            mailbox_state: "mailboxes-0",
            shared: false,
            hidden: Vec::new(),
            own_uploads_only: false,
            withheld: Arc::default(),
            session_withholds: false,
            data_down: Arc::default(),
            session_state: Arc::new(std::sync::Mutex::new("session-0")),
            owner: None,
            sharing: Sharing::default(),
        }
    }
}

struct Mock {
    connected: ConnectedClient,
    task: tokio::task::JoinHandle<()>,
    calls: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
    /// TCP connections the server accepted.
    connections: Arc<std::sync::atomic::AtomicUsize>,
    /// The EmailSubmissions the server keeps.
    submissions: Arc<std::sync::Mutex<Vec<Value>>>,
    refuse_recipients: Arc<std::sync::Mutex<Vec<(&'static str, &'static str)>>>,
    /// The blobs downloaded, in order.
    downloads: Arc<std::sync::Mutex<Vec<String>>>,
    /// Where the server keeps the Emails it tracks, and what changed there.
    places: Arc<std::sync::Mutex<HashMap<String, Value>>>,
    originals: Arc<std::sync::Mutex<HashMap<String, String>>>,
    mail_log: Option<MailLog>,
}

impl Mock {
    /// The account whose calendars the server has for the session's mail.
    fn place(&self) -> super::super::calendars::Place<'_> {
        super::super::calendars::Place::of(&self.connected).unwrap()
    }

    /// The arguments of every recorded call to `method`, in order.
    fn calls(&self, method: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == method)
            .map(|(_, arguments)| arguments.clone())
            .collect()
    }
}

impl MockJmap {
    async fn start(self) -> Mock {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let core = json!({
            "maxSizeUpload": 50_000_000, "maxConcurrentUpload": 4,
            "maxSizeRequest": 10_000_000, "maxConcurrentRequests": self.takes_at_once,
            "maxCallsInRequest": 16, "maxObjectsInGet": self.max_objects_in_get,
            "maxObjectsInSet": self.max_objects_in_set.unwrap_or(500),
            "collationAlgorithms": []
        });
        let mail = json!({
            "maxMailboxesPerEmail": null, "maxMailboxDepth": 10,
            "maxSizeMailboxName": 255, "maxSizeAttachmentsPerEmail": 50_000_000,
            "emailQuerySortOptions": ["receivedAt"], "mayCreateTopLevelMailbox": true
        });
        // As RFC 8621 and Fastmail have it: extensions as an object.
        let submission = json!({
            "maxDelayedSend": self.max_delayed_send,
            "submissionExtensions": {"futurerelease": []}
        });
        let mut session = json!({
            "capabilities": {
                "urn:ietf:params:jmap:core": core,
                "urn:ietf:params:jmap:mail": mail,
                "urn:ietf:params:jmap:submission": submission
            },
            "accounts": {"mail-account": {
                "name": "Test", "isPersonal": true, "isReadOnly": false,
                "accountCapabilities": {
                    "urn:ietf:params:jmap:mail": mail,
                    "urn:ietf:params:jmap:submission": submission
                }
            }},
            "primaryAccounts": {"urn:ietf:params:jmap:mail": "mail-account"},
            "username": "reader@mail.example", "apiUrl": format!("{origin}/api"),
            "downloadUrl": format!("{origin}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
            "uploadUrl": format!("{origin}/upload/{{accountId}}"),
            "eventSourceUrl": format!("{origin}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
            "state": "session-0"
        });
        if let Some(server) = &self.contacts {
            let (may_create, before_rfc) = {
                let server = server.lock().unwrap();
                (!server.may_not_create, server.one_book)
            };
            let mut capability = json!({"mayCreateAddressBook": may_create});
            if !before_rfc {
                capability["maxAddressBooksPerCard"] = Value::Null;
            }
            session["capabilities"][CONTACTS] = json!({});
            session["accounts"]["mail-account"]["accountCapabilities"][CONTACTS] = capability;
            session["primaryAccounts"][CONTACTS] = json!("mail-account");
        }
        if let Some(server) = &self.calendars {
            let may_create = !server.lock().unwrap().may_not_create;
            session["capabilities"][CALENDARS] = json!({});
            session["accounts"]["mail-account"]["accountCapabilities"][CALENDARS] = json!({
                "maxCalendarsPerEvent": null, "minDateTime": "1900-01-01T00:00:00Z",
                "maxDateTime": "2100-01-01T00:00:00Z", "maxExpandedQueryDuration": "P1Y",
                "maxParticipantsPerEvent": null, "mayCreateCalendar": may_create
            });
            session["primaryAccounts"][CALENDARS] = json!("mail-account");
        }
        let mut account = client::SessionAccount::Own(None);
        if self.shared {
            session["accounts"]["own-account"] = session["accounts"]["mail-account"].clone();
            session["accounts"]["mail-account"]["name"] = json!("team@mail.example");
            session["accounts"]["mail-account"]["isPersonal"] = json!(false);
            session["accounts"]["mail-account"]["isReadOnly"] = json!(self.read_only);
            for (_, primary) in session["primaryAccounts"].as_object_mut().unwrap() {
                *primary = json!("own-account");
            }
            account = client::SessionAccount::Shared("mail-account");
        }
        if self.owner.is_some() || !self.sharing.lock().unwrap().is_empty() {
            session["capabilities"][PRINCIPALS] = json!({});
        }
        if let Some(owner) = self.owner {
            let shared = &mut session["accounts"]["mail-account"]["accountCapabilities"];
            shared["urn:ietf:params:jmap:principals:owner"] = json!({
                "accountIdForPrincipal": "own-account", "principalId": "p-owner"
            });
            if let Owner::Session(address) = owner {
                shared[PRINCIPALS] = json!({
                    "currentUserPrincipalId": null,
                    CALENDARS: {"accountId": "mail-account", "calendarAddress": address}
                });
            }
        }
        let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let downloads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let submissions = self.submissions.clone();
        let refuse_recipients = self.refuse_recipients.clone();
        let places = self.places.clone();
        let originals = self.originals.clone();
        let mail_log = self.mail_log.clone();
        let server = Arc::new((self, session));
        let task = tokio::spawn({
            let calls = calls.clone();
            let connections = connections.clone();
            let downloads = downloads.clone();
            async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    connections.fetch_add(1, Ordering::SeqCst);
                    let server = server.clone();
                    let calls = calls.clone();
                    let downloads = downloads.clone();
                    tokio::spawn(async move {
                        let (mock, session) = &*server;
                        mock.serve(stream, session, &calls, &downloads).await;
                    });
                }
            }
        });
        let connected = client::connect_as(
            crate::net::proxy::Owner::App,
            "reader@mail.example",
            "reader@mail.example",
            "example-password",
            &origin,
            account,
        )
        .await
        .unwrap();
        Mock {
            connected,
            task,
            calls,
            connections,
            submissions,
            refuse_recipients,
            downloads,
            places,
            originals,
            mail_log,
        }
    }

    async fn serve(
        &self,
        stream: tokio::net::TcpStream,
        session: &Value,
        calls: &std::sync::Mutex<Vec<(String, Value)>>,
        downloads: &std::sync::Mutex<Vec<String>>,
    ) {
        let mut stream = BufReader::new(stream);
        // Like a real server, keep the connection open for further requests.
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let get = line.starts_with("GET ");
            let upload = line.starts_with("POST /upload/");
            let download = line.starts_with("GET /download/");
            // GET /download/{accountId}/{blobId}/{name}?accept={type} HTTP/1.1
            let blob = if download {
                line.split('/').nth(3).unwrap_or_default().to_owned()
            } else {
                String::new()
            };
            // POST /upload/{accountId} HTTP/1.1
            let account = line.split(['/', ' ']).nth(3).unwrap_or_default().to_owned();
            let mut length = 0;
            loop {
                line.clear();
                if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut body = vec![0; length];
            if stream.read_exact(&mut body).await.is_err() {
                return;
            }
            let mut status = "200 OK";
            let mut hold = Duration::ZERO;
            let mut called = Vec::new();
            let request = !get && !upload;
            let too_many = request
                && self.answering.fetch_add(1, Ordering::SeqCst)
                    >= self.at_once.load(Ordering::SeqCst);
            let cancelled = calls.lock().unwrap().last().is_some_and(|(method, args)| {
                method == "EmailSubmission/set" && !args["update"].is_null()
            });
            let full = request && cancelled && self.full_after_cancel.swap(false, Ordering::SeqCst);
            if request && self.is_for(&body, |someone| someone.lost) {
                self.answering.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            let limited = request && self.is_for(&body, |someone| someone.limited);
            let refused = full || too_many || limited;
            let response = if refused {
                let refused = ("refused request".to_owned(), Value::Null);
                calls.lock().unwrap().push(refused);
                status = "400 Bad Request";
                json!({
                    "type": "urn:ietf:params:jmap:error:limit", "status": 400,
                    "limit": "maxConcurrentRequests"
                })
                .to_string()
            } else if download {
                downloads.lock().unwrap().push(blob.clone());
                let original = self.originals.lock().unwrap().get(&blob).cloned();
                let listed = self.blobs.iter().find(|(id, _)| *id == blob);
                original
                    .or(listed.map(|(_, content)| (*content).to_owned()))
                    .unwrap_or_else(|| {
                        "From: sender@mail.example\r\nSubject: Conversation\r\n\r\nBody\r\n"
                            .to_owned()
                    })
            } else if get {
                if self.session_down.load(Ordering::SeqCst) {
                    status = "500 Internal Server Error";
                    json!({"type": "about:blank", "status": 500}).to_string()
                } else {
                    let mut session = session.clone();
                    for (id, account) in self.shared_accounts.lock().unwrap().iter() {
                        session["accounts"][id] = account.clone();
                    }
                    for (id, someone) in self.sharing.lock().unwrap().iter() {
                        session["accounts"][id] = someone.account.clone();
                    }
                    // Each reading of the Session is recorded as a call.
                    calls
                        .lock()
                        .unwrap()
                        .push(("session".to_owned(), Value::Null));
                    if self.session_withholds {
                        let shared = &mut session["accounts"]["mail-account"];
                        let listed = shared["accountCapabilities"].as_object_mut().unwrap();
                        for data in self.withheld.lock().unwrap().iter() {
                            listed.remove(&format!("urn:ietf:params:jmap:{data}"));
                        }
                    }
                    session["state"] = json!(*self.session_state.lock().unwrap());
                    session.to_string()
                }
            } else if upload && self.own_uploads_only && account != "own-account" {
                let refused = ("refused upload".to_owned(), json!(account));
                calls.lock().unwrap().push(refused);
                status = "403 Forbidden";
                json!({"type": "about:blank", "status": 403}).to_string()
            } else if upload {
                let mut calls = calls.lock().unwrap();
                calls.push(("upload".to_owned(), json!(body.len())));
                let uploads = calls.iter().filter(|(name, _)| name == "upload").count();
                if !String::from_utf8_lossy(&body).contains("<plans@mail.example>") {
                    let own = format!("uploaded-{uploads}");
                    self.own_ids.lock().unwrap().insert(own);
                }
                json!({
                    "accountId": account, "type": "message/rfc822",
                    "blobId": format!("uploaded-{uploads}"), "size": body.len()
                })
                .to_string()
            } else {
                let request: Value = serde_json::from_slice(&body).unwrap();
                // Like Fastmail, reject any capability the session does not
                // advertise (RFC 8620 §3.6.1).
                let unknown = request["using"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|capability| session["capabilities"].get(*capability).is_none());
                if let Some(capability) = unknown {
                    status = "400 Bad Request";
                    json!({
                        "type": "urn:ietf:params:jmap:error:unknownCapability",
                        "status": 400,
                        "detail": format!("unknown capability {capability}")
                    })
                    .to_string()
                } else {
                    let cut = {
                        let mut cut_at = self.cut_at.lock().unwrap();
                        let calls = request["methodCalls"].as_array().unwrap();
                        let cut = cut_at.is_some_and(|at| calls.iter().any(|call| call[0] == at));
                        if cut {
                            *cut_at = None;
                        }
                        cut
                    };
                    if cut {
                        self.answering.fetch_sub(1, Ordering::SeqCst);
                        return;
                    }
                    // Requests are recorded as calls of "request".
                    calls
                        .lock()
                        .unwrap()
                        .push(("request".to_owned(), Value::Null));
                    let mut responses = Vec::new();
                    for call in request["methodCalls"].as_array().unwrap() {
                        let method = call[0].as_str().unwrap();
                        let call_id = &call[2];
                        calls
                            .lock()
                            .unwrap()
                            .push((method.to_owned(), call[1].clone()));
                        called.push(method.to_owned());
                        if let Some(delay) = self.delay.and_then(|delay| delay(method, &call[1])) {
                            hold = hold.max(delay);
                        }
                        let arguments = match resolved(&call[1], &responses) {
                            Ok(arguments) => arguments,
                            Err(error) => {
                                responses.push(json!(["error", error, call_id]));
                                continue;
                            }
                        };
                        match self.answer(method, &arguments) {
                            Ok(payload) => {
                                let implicit = implicit_email_set(
                                    method,
                                    &call[1],
                                    &payload,
                                    &self.submissions.lock().unwrap(),
                                );
                                responses.push(json!([method, payload, call_id]));
                                // Its answer follows the submission's, under
                                // the same call id (RFC 8621 section 7.5).
                                if let Some(arguments) = implicit {
                                    let payload = self.email_set(&arguments, true);
                                    responses.push(json!(["Email/set", payload, call_id]));
                                }
                            }
                            Err(error) => responses.push(json!(["error", error, call_id])),
                        }
                    }
                    let state = *self.session_state.lock().unwrap();
                    json!({"methodResponses": responses, "sessionState": state}).to_string()
                }
            };
            let content_type = if download {
                "message/rfc822"
            } else if refused {
                "application/problem+json"
            } else {
                "application/json"
            };
            let http = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{}",
                response.len(),
                response
            );
            tokio::time::sleep(hold).await;
            let asked = |method: &&str| called.iter().any(|called| called == method);
            while self.holds.lock().unwrap().as_ref().is_some_and(asked) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            if request {
                self.answering.fetch_sub(1, Ordering::SeqCst);
            }
            let lost = self.loses.lock().unwrap().take_if(|lost| asked(lost));
            if lost.is_some() {
                return;
            }
            if let Some(whole) = self.slow_downloads.filter(|_| download) {
                // Its headers come at once.
                let (headers, content) = http.as_bytes().split_at(http.len() - response.len());
                if stream.get_mut().write_all(headers).await.is_err() {
                    return;
                }
                for piece in content.chunks(content.len().div_ceil(10)) {
                    tokio::time::sleep(whole / 10).await;
                    if stream.get_mut().write_all(piece).await.is_err() {
                        return;
                    }
                }
                continue;
            }
            // The client may have given up on a slow answer.
            if stream.get_mut().write_all(http.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    /// Whether a request is for the account or the principal of someone who
    /// is `so`.
    fn is_for(&self, request: &[u8], so: fn(&Someone) -> bool) -> bool {
        let request: Value = serde_json::from_slice(request).unwrap();
        let calls = request["methodCalls"].as_array().unwrap();
        let asked_for = |account: &String, someone: &Someone| {
            let principal = someone.principal.as_ref().map(|theirs| &theirs["id"]);
            calls.iter().any(|call| {
                let ids = call[1]["ids"].as_array();
                call[1]["accountId"] == *account
                    || ids.is_some_and(|ids| ids.iter().any(|id| Some(id) == principal))
            })
        };
        let sharing = self.sharing.lock().unwrap();
        sharing
            .iter()
            .any(|(account, someone)| so(someone) && asked_for(account, someone))
    }

    fn answer(&self, method: &str, args: &Value) -> std::result::Result<Value, Value> {
        let has = |data| {
            if self.data_down.load(Ordering::SeqCst) {
                return Err(json!({"type": "serverFail"}));
            }
            if self.withheld.lock().unwrap().contains(&data) {
                return Err(json!({"type": "accountNotSupportedByMethod"}));
            }
            Ok(())
        };
        if method.starts_with("AddressBook/") || method.starts_with("ContactCard/") {
            has("contacts")?;
            let contacts = self.contacts.as_ref().expect("the server offers contacts");
            return contacts.lock().unwrap().answer(method, args);
        }
        if method.starts_with("Calendar/")
            || method.starts_with("CalendarEvent/")
            || method.starts_with("ParticipantIdentity/")
        {
            let account = args["accountId"].as_str().unwrap();
            if let Some(someone) = self.sharing.lock().unwrap().get_mut(account) {
                if someone.down {
                    return Err(json!({"type": "serverFail"}));
                }
                return match &mut someone.calendars {
                    Some(calendars) => calendars.answer(method, args),
                    None => Err(json!({"type": "accountNotSupportedByMethod"})),
                };
            }
            if !["mail-account", "own-account"].contains(&account) {
                return Err(json!({"type": "accountNotFound"}));
            }
            has("calendars")?;
            let calendars = self
                .calendars
                .as_ref()
                .expect("the server offers calendars");
            return calendars.lock().unwrap().answer(method, args);
        }
        Ok(match method {
            "Email/changes" => {
                if let Some(log) = &self.mail_log {
                    return logged_changes(&log.lock().unwrap(), 0, args);
                }
                let changes = self.changes.as_ref().unwrap();
                json!({
                    "accountId": "mail-account", "oldState": "state-0",
                    "newState": "state-1", "hasMoreChanges": false,
                    "created": changes["created"], "updated": changes["updated"],
                    "destroyed": changes["destroyed"]
                })
            }
            "Email/query" => {
                let received = |value: &Value| {
                    chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap()).unwrap()
                };
                // One condition, or the conditions of an AND.
                let conditions = match args["filter"].get("conditions") {
                    Some(conditions) => conditions.as_array().unwrap().clone(),
                    None => vec![args["filter"].clone()],
                };
                let condition = |name: &str| conditions.iter().find_map(|c| c.get(name).cloned());
                let after = condition("after").map(|value| received(&value));
                let before = condition("before").map(|value| received(&value));
                let mailbox = condition("inMailbox");
                let other_than = condition("inMailboxOtherThan");
                // The mailboxes of a NOT.
                let none_of = conditions
                    .iter()
                    .filter(|c| c["operator"] == "NOT")
                    .flat_map(|c| c["conditions"].as_array().unwrap())
                    .map(|c| c["inMailbox"].as_str().unwrap())
                    .collect::<Vec<_>>();
                let not_keywords = conditions
                    .iter()
                    .filter_map(|c| c.get("notKeyword")?.as_str())
                    .collect::<Vec<_>>();
                // Only Message-ID, as a value in angle brackets.
                let header = condition("header");
                if header.is_some() && self.no_header_search {
                    return Err(json!({"type": "unsupportedFilter"}));
                }
                let message_id = header.as_ref().map(|header| {
                    assert_eq!(header[0], "Message-ID");
                    json!(header[1].as_str().unwrap().trim_matches(['<', '>']))
                });
                // In a mailbox other than those excluded.
                let outside = |email: &Value| {
                    other_than.as_ref().is_none_or(|excluded| {
                        let excluded = excluded.as_array().unwrap();
                        let mailboxes = email["mailboxIds"].as_object().unwrap();
                        mailboxes.keys().any(|id| !excluded.contains(&json!(id)))
                    })
                };
                let named = |email: &Value| {
                    message_id
                        .as_ref()
                        .is_none_or(|id| email["messageId"].as_array().unwrap().contains(id))
                };
                let seen = self.seen.lock().unwrap().clone();
                let limit = args["limit"]
                    .as_u64()
                    .map_or(usize::MAX, |limit| limit as usize);
                let position = args["position"].as_u64().unwrap_or(0) as usize;
                let position = position.saturating_sub(self.pages_overlap.into());
                let places = self.places.lock().unwrap();
                let mut kept = self.kept();
                if message_id.is_some() && self.search_behind {
                    kept.truncate(self.emails.len());
                }
                let emails = kept.iter().filter_map(|email| current(email, &places));
                let matching = emails
                    .filter(|email| {
                        after.is_none_or(|after| received(&email["receivedAt"]) >= after)
                            && before.is_none_or(|before| received(&email["receivedAt"]) < before)
                            && mailbox.as_ref().is_none_or(|mailbox| {
                                email["mailboxIds"][mailbox.as_str().unwrap()] == true
                            })
                            && none_of.iter().all(|id| email["mailboxIds"][id] != true)
                            && outside(email)
                            && named(email)
                            && not_keywords.iter().all(|keyword| {
                                email["keywords"][keyword] != true
                                    && !(*keyword == "$seen"
                                        && seen.iter().any(|id| email["id"] == id.as_str()))
                            })
                    })
                    .map(|email| email["id"].clone())
                    .collect::<Vec<_>>();
                let ids = matching
                    .iter()
                    .skip(position)
                    .take(limit)
                    .collect::<Vec<_>>();
                json!({
                    "accountId": "mail-account", "queryState": "query-0",
                    "canCalculateChanges": false, "position": position,
                    "total": matching.len(), "ids": ids
                })
            }
            "Email/set" if self.read_only => return Err(json!({"type": "accountReadOnly"})),
            "Email/set" => {
                if let Some((id, mailbox)) = self.filed_meanwhile
                    && args["destroy"]
                        .as_array()
                        .is_some_and(|ids| ids.contains(&json!(id)))
                {
                    let mut places = self.places.lock().unwrap();
                    let filed = &mut places.get_mut(id).unwrap()["mailboxIds"];
                    if filed.get(mailbox).is_none() {
                        filed[mailbox] = json!(true);
                        self.log_mail(id, Change::Updated);
                    }
                }
                // Nothing changes once the state asked for has passed (RFC
                // 8620 section 5.3).
                if let (Some(log), Some(state)) = (&self.mail_log, args["ifInState"].as_str())
                    && state != logged_state(log.lock().unwrap().len())
                {
                    return Err(json!({"type": "stateMismatch"}));
                }
                let answer = self.email_set(args, false);
                if *self.trouble.lock().unwrap() == Some(Trouble::AnswerLost) {
                    return Err(json!({"type": "serverPartialFail"}));
                }
                answer
            }
            // Each import is a new Email, named after its blob.
            "Email/import" => {
                if let Some(imported) = &self.imported
                    && self.late_import.swap(false, Ordering::SeqCst)
                {
                    let mut places = self.places.lock().unwrap();
                    places.insert("E-late".to_owned(), draft_in("drafts-remote"));
                    let mut imported = imported.lock().unwrap();
                    let mut late = plans_draft("E-late");
                    if !self.late_is_anothers
                        && let Some(lost) = imported.last()
                    {
                        late["receivedAt"] = lost["receivedAt"].clone();
                    }
                    imported.push(late);
                    self.late_arrived.store(true, Ordering::SeqCst);
                }
                if let Some(id) = self.sent_meanwhile {
                    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {}});
                    self.places.lock().unwrap().insert(id.to_owned(), sent);
                }
                if let Some(id) = self.replaced_meanwhile {
                    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {}});
                    let mut places = self.places.lock().unwrap();
                    places.insert("E1".to_owned(), Value::Null);
                    places.insert(id.to_owned(), sent);
                }
                let state = self.mail_state();
                if args["ifInState"]
                    .as_str()
                    .is_some_and(|wanted| self.never_rests || wanted != state)
                {
                    return Err(json!({"type": "stateMismatch"}));
                }
                let mut created = serde_json::Map::new();
                let mut not_created = serde_json::Map::new();
                for (create_id, import) in args["emails"].as_object().into_iter().flatten() {
                    if self.refuse_imports {
                        not_created.insert(create_id.clone(), json!({"type": "forbidden"}));
                        continue;
                    }
                    let blob = import["blobId"].as_str().unwrap();
                    if let Some(imported) = &self.imported {
                        let mut places = self.places.lock().unwrap();
                        if self.one_per_message
                            && !self.own_ids.lock().unwrap().contains(blob)
                            && let Some((id, _)) = places
                                .iter()
                                .filter(|(_, place)| !place.is_null())
                                .max_by_key(|(id, _)| id.as_str())
                        {
                            let mut refused = json!({"type": "alreadyExists"});
                            if !self.hides_existing {
                                refused["existingId"] = json!(id);
                            }
                            not_created.insert(create_id.clone(), refused);
                            continue;
                        }
                        let id = format!("E-{blob}");
                        places.insert(id.clone(), draft_in("drafts-remote"));
                        let mut email = plans_draft(&id);
                        email["receivedAt"] = import["receivedAt"].clone();
                        imported.lock().unwrap().push(email);
                    }
                    created.insert(
                        create_id.clone(),
                        json!({
                            "id": format!("E-{blob}"), "blobId": blob,
                            "threadId": "t-imported", "size": 100
                        }),
                    );
                }
                if self.lose_import.swap(false, Ordering::SeqCst) {
                    return Err(json!({"type": "serverPartialFail"}));
                }
                json!({
                    "accountId": "mail-account", "oldState": "state-0", "newState": "state-1",
                    "created": created, "notCreated": not_created
                })
            }
            "Email/get" => {
                let ids = args["ids"].as_array().unwrap();
                if self.fail_on.as_ref().is_some_and(|(id, fail)| {
                    ids.iter().any(|requested| requested == id) && fail.load(Ordering::SeqCst)
                }) {
                    return Err(json!({"type": "serverFail"}));
                }
                let kept = self.kept();
                let places = self.places.lock().unwrap();
                let mut list = Vec::new();
                let mut not_found = Vec::new();
                for id in ids {
                    let known = kept.iter().find(|email| &email["id"] == id);
                    let tracked = id.as_str().is_some_and(|id| places.contains_key(id));
                    let known = known.cloned().or(tracked.then(|| json!({"id": id})));
                    let email = known
                        .filter(|_| !self.missing.iter().any(|missing| id == missing))
                        .and_then(|email| current(&email, &places))
                        .and_then(|email| self.shown(email));
                    match email {
                        Some(email) => list.push(email),
                        None => not_found.push(id),
                    }
                }
                let state = self.mail_state();
                json!({"accountId": "mail-account", "state": state, "list": list, "notFound": not_found})
            }
            // Like Stalwart, a Mailbox/get without ids returns no more than
            // maxObjectsInGet mailboxes, without saying so.
            "Mailbox/get" => {
                let made = self.made_mailboxes.lock().unwrap();
                let shown =
                    self.mailboxes.iter().chain(made.iter()).filter(|mailbox| {
                        !self.hidden.iter().any(|hidden| mailbox["id"] == *hidden)
                    });
                let list = match args["ids"].as_array() {
                    Some(ids) => shown
                        .filter(|mailbox| ids.contains(&mailbox["id"]))
                        .collect::<Vec<_>>(),
                    None => shown.take(self.max_objects_in_get).collect(),
                };
                let revision = self.mailbox_revision.load(Ordering::SeqCst);
                let state = if revision == 0 {
                    self.mailbox_state.to_owned()
                } else {
                    format!("mailboxes-{revision}")
                };
                json!({"accountId": "mail-account", "state": state, "list": list, "notFound": []})
            }
            "Mailbox/set" if args["destroy"].is_array() => {
                let n = self.mailbox_revision.load(Ordering::SeqCst);
                let old = format!("mailboxes-{n}");
                if args["ifInState"] != old {
                    return Err(json!({"type": "stateMismatch"}));
                }
                self.mailbox_revision.fetch_add(1, Ordering::SeqCst);
                let mut made = self.made_mailboxes.lock().unwrap();
                match (self.during_delete, n) {
                    (DuringDelete::Counts, 0 | 2) | (DuringDelete::Busy, _) => {
                        return Err(json!({"type": "stateMismatch"}));
                    }
                    (DuringDelete::Moved, 0) => {
                        made.iter_mut().find(|f| f["id"] == "child").unwrap()["parentId"] =
                            json!("neighbor");
                        return Err(json!({"type": "stateMismatch"}));
                    }
                    (DuringDelete::Added, 1) => {
                        let mut added = mailbox("new", "New", None);
                        added["parentId"] = json!("work");
                        made.push(added);
                        return Err(json!({"type": "stateMismatch"}));
                    }
                    _ => {}
                }
                made.retain(|f| f["id"] != args["destroy"][0]);
                json!({"accountId": "mail-account", "oldState": old,
                       "newState": format!("mailboxes-{}", n+1), "destroyed": args["destroy"]})
            }
            "Mailbox/set" => {
                let busy = &self.busy_mailboxes;
                if busy.load(Ordering::SeqCst) > 0 {
                    busy.fetch_sub(1, Ordering::SeqCst);
                    return Err(json!({"type": "serverUnavailable"}));
                }
                let (key, wanted) = args["create"].as_object().unwrap().iter().next().unwrap();
                let answer = |kind: &str, what: Value| {
                    json!({"accountId": "mail-account", "newState": "mailboxes-1",
                           kind: {key.as_str(): what}})
                };
                let mut made = self.made_mailboxes.lock().unwrap();
                // No two of one name are in the same one (RFC 8621 section 2).
                let taken = self.mailboxes.iter().chain(made.iter()).any(|mailbox| {
                    mailbox["name"] == wanted["name"] && mailbox["parentId"] == wanted["parentId"]
                });
                if self.refuse_mailboxes {
                    answer(
                        "notCreated",
                        json!({"type": "forbidden", "description": "No more"}),
                    )
                } else if taken {
                    answer("notCreated", json!({"type": "alreadyExists"}))
                } else {
                    let name = wanted["name"].as_str().unwrap();
                    let id = format!("made-{name}");
                    let mut new = mailbox(&id, name, None);
                    new["parentId"] = wanted["parentId"].clone();
                    made.push(new);
                    answer("created", json!({"id": id}))
                }
            }
            "Mailbox/changes" => {
                let changes = self.mailbox_changes.as_ref().unwrap();
                if let Some(error) = changes.get("error") {
                    return Err(json!({"type": error}));
                }
                json!({
                    "accountId": "mail-account", "oldState": args["sinceState"],
                    "newState": "mailboxes-new", "hasMoreChanges": changes["hasMoreChanges"],
                    "created": changes["created"], "updated": changes["updated"],
                    "destroyed": [], "updatedProperties": null
                })
            }
            "Mailbox/query" => {
                let position = args["position"].as_u64().unwrap_or(0) as usize;
                let limit = args["limit"]
                    .as_u64()
                    .map_or(usize::MAX, |limit| limit as usize);
                json!({
                    "accountId": "mail-account", "queryState": "mailbox-query-0",
                    "canCalculateChanges": false, "position": position,
                    "total": self.mailboxes.len(),
                    "ids": self.mailboxes.iter().skip(position).take(limit)
                        .map(|mailbox| &mailbox["id"]).collect::<Vec<_>>()
                })
            }
            "Principal/get" => {
                let own = if self.shared {
                    "own-account"
                } else {
                    "mail-account"
                };
                assert_eq!(args["accountId"], own);
                if self.data_down.load(Ordering::SeqCst) {
                    return Err(json!({"type": "serverFail"}));
                }
                let owner = match self.owner {
                    Some(Owner::Principal(address)) => Some(json!({
                        "id": "p-owner", "capabilities": {
                            CALENDARS: {"accountId": "mail-account", "calendarAddress": address}
                        }
                    })),
                    _ => None,
                };
                let sharing = self.sharing.lock().unwrap();
                // Like Cyrus, where others have no principals.
                if sharing.values().any(|someone| someone.principal.is_none())
                    && args["properties"]
                        .as_array()
                        .is_some_and(|properties| properties.contains(&json!("capabilities")))
                {
                    return Err(json!({"type": "invalidArguments"}));
                }
                let principals = sharing
                    .values()
                    .filter_map(|someone| someone.principal.clone())
                    .chain(owner)
                    .collect::<Vec<_>>();
                let (found, missing) = args["ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .partition::<Vec<_>, _>(|id| {
                        principals.iter().any(|known| known["id"] == **id)
                    });
                json!({
                    "accountId": own, "state": "principals-0", "notFound": missing,
                    "list": principals
                        .iter()
                        .filter(|known| found.contains(&&known["id"]))
                        .collect::<Vec<_>>()
                })
            }
            "Identity/get" => json!({
                "accountId": "mail-account", "state": "identities-0", "notFound": [],
                "list": [{"id": "identity-1", "name": "Reader", "email": "reader@mail.example"}]
            }),
            "EmailSubmission/query" => {
                let submissions = self.submissions.lock().unwrap();
                let filter = &args["filter"];
                let ids = submissions
                    .iter()
                    .filter(|submission| {
                        filter["emailIds"]
                            .as_array()
                            .is_none_or(|ids| ids.contains(&submission["emailId"]))
                            && filter
                                .get("undoStatus")
                                .is_none_or(|status| status == &submission["undoStatus"])
                    })
                    .map(|submission| submission["id"].clone())
                    .collect::<Vec<_>>();
                json!({
                    "accountId": "mail-account", "queryState": "submissions-0",
                    "canCalculateChanges": false, "position": 0,
                    "total": ids.len(), "ids": ids
                })
            }
            "EmailSubmission/get" if self.submissions_down.load(Ordering::SeqCst) => {
                return Err(json!({"type": "serverUnavailable"}));
            }
            "EmailSubmission/get" => {
                let submissions = self.submissions.lock().unwrap();
                let ids = args["ids"].as_array().unwrap();
                let list = submissions
                    .iter()
                    .filter(|submission| ids.contains(&submission["id"]))
                    .collect::<Vec<_>>();
                if let Some(broken) = self.broken_look.filter(|_| !list.is_empty()) {
                    return broken();
                }
                let not_found = ids
                    .iter()
                    .filter(|id| !list.iter().any(|submission| &submission["id"] == *id))
                    .collect::<Vec<_>>();
                json!({
                    "accountId": "mail-account",
                    "state": format!("submissions-{}", submissions.len()),
                    "list": list, "notFound": not_found
                })
            }
            // Holds a submission for HOLDFOR seconds, while maxDelayedSend
            // allows it; sends anything else at once.
            "EmailSubmission/set" => {
                if self.submitted_meanwhile.swap(false, Ordering::SeqCst) {
                    let mut earlier = args.clone();
                    earlier.as_object_mut().unwrap().remove("ifInState");
                    self.answer(method, &earlier)?;
                }
                let mut submissions = self.submissions.lock().unwrap();
                let old = format!("submissions-{}", submissions.len());
                if args["ifInState"].as_str().is_some_and(|state| state != old) {
                    return Err(json!({"type": "stateMismatch"}));
                }
                let mut created = serde_json::Map::new();
                for (create_id, submission) in args["create"].as_object().into_iter().flatten() {
                    let hold_for = submission["envelope"]["mailFrom"]["parameters"]["HOLDFOR"]
                        .as_str()
                        .and_then(|seconds| seconds.parse::<i64>().ok())
                        .filter(|seconds| {
                            !self.ignore_holds && *seconds <= self.max_delayed_send as i64
                        })
                        .unwrap_or(0);
                    let send_at = chrono::Utc::now() + chrono::Duration::seconds(hold_for);
                    let id = format!("S{}", submissions.len() + 1);
                    let refused = self.refuse_recipients.lock().unwrap().clone();
                    let mut envelope = submission["envelope"].clone();
                    let mut delivery = Value::Null;
                    let mut nobody = false;
                    if !refused.is_empty() {
                        if envelope.is_null() {
                            envelope = json!({
                                "mailFrom": {"email": "reader@mail.example"},
                                "rcptTo": [{"email": "alice@mail.example"},
                                           {"email": "boss@mail.example"}]
                            });
                        }
                        let taken = if hold_for > 0 { "queued" } else { "yes" };
                        let to = envelope["rcptTo"].as_array().unwrap().iter();
                        delivery = to
                            .map(|to| {
                                let email = to["email"].as_str().unwrap();
                                let refused = refused.iter().find(|(refused, _)| *refused == email);
                                let (delivered, reply) =
                                    refused.map_or((taken, "250 2.1.5 OK"), |(_, reply)| ("no", *reply));
                                let status = json!({
                                    "delivered": delivered, "smtpReply": reply, "displayed": "unknown"
                                });
                                (email.to_owned(), status)
                            })
                            .collect::<serde_json::Map<_, _>>()
                            .into();
                        let mut all = delivery.as_object().unwrap().values();
                        nobody = all.all(|status| status["delivered"] == "no");
                    }
                    let status = if hold_for > 0 && !nobody {
                        "pending"
                    } else {
                        "final"
                    };
                    submissions.push(json!({
                        "id": id, "emailId": submission["emailId"],
                        "identityId": submission["identityId"],
                        "envelope": envelope,
                        "undoStatus": status,
                        "deliveryStatus": delivery,
                        "sendAt": send_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    }));
                    created.insert(create_id.clone(), json!({"id": id}));
                }
                let mut updated = serde_json::Map::new();
                let mut not_updated = serde_json::Map::new();
                for (id, change) in args["update"].as_object().into_iter().flatten() {
                    let Some(submission) = submissions
                        .iter_mut()
                        .find(|submission| &submission["id"] == id)
                    else {
                        not_updated.insert(id.clone(), json!({"type": "notFound"}));
                        continue;
                    };
                    if change["undoStatus"] == "canceled" && submission["undoStatus"] == "pending" {
                        submission["undoStatus"] = json!("canceled");
                        updated.insert(id.clone(), Value::Null);
                    } else {
                        not_updated.insert(id.clone(), json!({"type": "cannotUnsend"}));
                    }
                }
                json!({
                    "accountId": "mail-account", "oldState": old,
                    "newState": format!("submissions-{}", submissions.len()),
                    "created": created, "updated": updated,
                    "notCreated": {}, "notUpdated": not_updated,
                    "destroyed": [], "notDestroyed": {}
                })
            }
            other => panic!("unexpected method {other}"),
        })
    }

    /// The state of the server's mail.
    fn mail_state(&self) -> String {
        match &self.mail_log {
            Some(log) => logged_state(log.lock().unwrap().len()),
            None if self.late_arrived.load(Ordering::SeqCst) => "state-late".to_owned(),
            None if self.changes.is_some() => "state-1".to_owned(),
            None => "state-0".to_owned(),
        }
    }

    /// The Emails the server was started with, and those it took since.
    fn kept(&self) -> Vec<Value> {
        let mut kept = self.emails.clone();
        if let Some(imported) = &self.imported {
            kept.extend(imported.lock().unwrap().iter().cloned());
        }
        kept
    }

    /// Add to what Email/changes tells, if the server keeps track.
    fn log_mail(&self, id: &str, change: Change) {
        if let Some(log) = &self.mail_log {
            log.lock().unwrap().push((id.to_owned(), change));
        }
    }

    /// Email/set, as a client asks it, or as a submission's
    /// `onSuccessUpdateEmail` and `onSuccessDestroyEmail` make it (RFC 8621
    /// section 7.5).
    fn email_set(&self, args: &Value, by_submission: bool) -> Value {
        let scheduled = self
            .mailboxes
            .iter()
            .find(|mailbox| mailbox["role"] == "scheduled")
            .and_then(|mailbox| mailbox["id"].as_str());
        let count = args["update"].as_object().map_or(0, |update| update.len())
            + args["destroy"].as_array().map_or(0, Vec::len);
        let trouble = *self.trouble.lock().unwrap();
        let refused = match trouble {
            Some(Trouble::Refused) => true,
            Some(Trouble::Conflict | Trouble::ConflictThenBusy) => count > 1,
            _ => false,
        };
        let busy = trouble == Some(Trouble::ConflictThenBusy) && count == 1;
        let mut places = self.places.lock().unwrap();
        let mut updated = serde_json::Map::new();
        let mut not_updated = serde_json::Map::new();
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            if refused {
                not_updated.insert(id.clone(), json!({"type": "forbidden"}));
                continue;
            }
            if let Some((keyword, error)) = self.refuse_keyword
                && patch.get(format!("keywords/{keyword}")) == Some(&json!(true))
            {
                not_updated.insert(id.clone(), json!({"type": error}));
                continue;
            }
            if self.refuse_updates {
                not_updated.insert(
                    id.clone(),
                    json!({"type": "invalidProperties", "properties": ["mailboxIds"]}),
                );
                continue;
            }
            if self.updates_too_fast || busy {
                not_updated.insert(id.clone(), json!({"type": "rateLimit"}));
                continue;
            }
            if self.conflict.swap(false, Ordering::SeqCst) {
                not_updated.insert(id.clone(), json!({"type": "forbidden"}));
                continue;
            }
            // Like Cyrus: a keyword or mailbox is only ever true (RFC 8621),
            // and a patch takes one away with null (RFC 8620 section 5.3).
            let invalid = patch
                .as_object()
                .into_iter()
                .flatten()
                .find(|(path, value)| match path.split_once('/') {
                    Some(("keywords" | "mailboxIds", _)) => {
                        *value != &json!(true) && !value.is_null()
                    }
                    None if *path == "keywords" || *path == "mailboxIds" => !value
                        .as_object()
                        .is_some_and(|set| set.values().all(|value| value == &json!(true))),
                    _ => false,
                });
            if let Some((path, _)) = invalid {
                not_updated.insert(
                    id.clone(),
                    json!({"type": "invalidProperties", "properties": [path]}),
                );
                continue;
            }
            if places.get(id).is_some_and(Value::is_null) {
                not_updated.insert(id.clone(), json!({"type": "notFound"}));
                continue;
            }
            if let Some(place) = places.get_mut(id) {
                // Into or out of Scheduled, by name or by a whole new set
                // of mailboxes.
                let moves_scheduled = scheduled.is_some_and(|scheduled| {
                    patch.get(format!("mailboxIds/{scheduled}")).is_some()
                        || patch["mailboxIds"].get(scheduled).is_some()
                        || (patch.get("mailboxIds").is_some()
                            && place["mailboxIds"].get(scheduled).is_some())
                });
                let mut patched = place.clone();
                apply_patch(&mut patched, patch);
                if (self.guard_scheduled && !by_submission && moves_scheduled)
                    || self.forbids(place, &patched)
                {
                    not_updated.insert(id.clone(), json!({"type": "forbidden"}));
                    continue;
                }
                *place = patched;
                self.log_mail(id, Change::Updated);
            }
            if patch["keywords/$seen"] == true && !self.forget_seen {
                self.seen.lock().unwrap().push(id.clone());
            }
            updated.insert(id.clone(), Value::Null);
        }
        let mut destroyed = Vec::new();
        let mut not_destroyed = serde_json::Map::new();
        for id in args["destroy"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap();
            // Like Cyrus, nothing destroys mail in Scheduled.
            let held = scheduled.is_some_and(|scheduled| {
                places
                    .get(id)
                    .is_some_and(|place| place["mailboxIds"].get(scheduled).is_some())
            });
            let kept = places
                .get(id)
                .is_some_and(|place| self.forbids(place, &Value::Null));
            if self.gone.contains(&id) {
                not_destroyed.insert(id.to_owned(), json!({"type": "notFound"}));
            } else if refused || (self.guard_scheduled && held) || kept {
                not_destroyed.insert(id.to_owned(), json!({"type": "forbidden"}));
            } else {
                if let Some(place) = places.get_mut(id) {
                    *place = Value::Null;
                    self.log_mail(id, Change::Destroyed);
                }
                destroyed.push(id.to_owned());
            }
        }
        json!({
            "accountId": "mail-account", "oldState": "state-0", "newState": "state-1",
            "created": {}, "updated": updated, "destroyed": destroyed,
            "notCreated": {}, "notUpdated": not_updated, "notDestroyed": not_destroyed
        })
    }

    /// `email` without the mailboxes the user isn't told of. None when it is
    /// in no other.
    fn shown(&self, mut email: Value) -> Option<Value> {
        if let Some(mailboxes) = email["mailboxIds"].as_object_mut() {
            mailboxes.retain(|id, _| !self.hidden.contains(&id.as_str()));
            if mailboxes.is_empty() {
                return None;
            }
        }
        Some(email)
    }

    /// Whether the rights of the mailboxes an Email is in, or is to be in,
    /// don't allow changing it from `place` to `patched`, or destroying it
    /// when that is null (RFC 8621 section 2).
    fn forbids(&self, place: &Value, patched: &Value) -> bool {
        let refuses = |mailbox: &String, right: &str| {
            self.mailboxes
                .iter()
                .any(|known| known["id"] == mailbox.as_str() && known["myRights"][right] == false)
        };
        let set = |place: &Value, property: &str| -> HashSet<String> {
            let set = place[property].as_object().into_iter().flatten();
            set.map(|(name, _)| name.clone()).collect()
        };
        let (before, after) = (set(place, "mailboxIds"), set(patched, "mailboxIds"));
        let (had, has) = (set(place, "keywords"), set(patched, "keywords"));
        before
            .difference(&after)
            .any(|id| refuses(id, "mayRemoveItems"))
            || after
                .difference(&before)
                .any(|id| refuses(id, "mayAddItems"))
            || (!patched.is_null()
                && had.symmetric_difference(&has).any(|keyword| {
                    let right = match keyword.as_str() {
                        "$seen" => "maySetSeen",
                        _ => "maySetKeywords",
                    };
                    before.iter().any(|id| refuses(id, right))
                }))
    }
}

/// `email` as Email/set last left it, for one of `places`. None once it's
/// destroyed.
fn current(email: &Value, places: &HashMap<String, Value>) -> Option<Value> {
    let mut email = email.clone();
    if let Some(place) = email["id"].as_str().and_then(|id| places.get(id)) {
        if place.is_null() {
            return None;
        }
        email["mailboxIds"] = place["mailboxIds"].clone();
        email["keywords"] = place["keywords"].clone();
    }
    Some(email)
}

/// Apply an Email/set patch (RFC 8620 section 5.3) to where an Email is: a
/// whole `mailboxIds` or `keywords`, or one of them by its path. Keywords
/// are case-insensitive, and a server reports them in lowercase.
/// The arguments of a call with each result reference (RFC 8620 section
/// 3.7) replaced by what it refers to in the answers before it.
fn resolved(arguments: &Value, answers: &[Value]) -> std::result::Result<Value, Value> {
    let Value::Object(arguments) = arguments else {
        return Ok(arguments.clone());
    };
    let mut resolved = serde_json::Map::new();
    for (key, value) in arguments {
        let Some(name) = key.strip_prefix('#') else {
            resolved.insert(key.clone(), value.clone());
            continue;
        };
        let target = answers
            .iter()
            .find(|answer| answer[2] == value["resultOf"] && answer[0] == value["name"])
            .and_then(|answer| answer[1].pointer(value["path"].as_str()?));
        match target {
            Some(target) => resolved.insert(name.to_owned(), target.clone()),
            None => return Err(json!({"type": "invalidResultReference"})),
        };
    }
    Ok(Value::Object(resolved))
}

/// What happened to an object in one change (RFC 8620 section 5.2).
#[derive(Clone, Copy, PartialEq)]
enum Change {
    Created,
    Updated,
    Destroyed,
}

/// Puts `object` in `objects`, in place of the one with its id, and logs
/// whether that created or updated it.
fn put_logged(objects: &mut Vec<Value>, log: &mut Vec<(String, Change)>, object: Value) {
    let id = object["id"].as_str().unwrap().to_owned();
    let change = match objects.iter_mut().find(|known| known["id"] == object["id"]) {
        Some(known) => {
            *known = object;
            Change::Updated
        }
        None => {
            objects.push(object);
            Change::Created
        }
    };
    log.push((id, change));
}

/// The state of a type of the mock server: how many changes it logged.
fn logged_state(changes: usize) -> String {
    format!("s{changes}")
}

/// What /get answers from `objects`, whose changes `log` has (RFC 8620
/// section 5.1): those of its `ids`, or every one.
fn logged_get(objects: &[Value], log: &[(String, Change)], args: &Value) -> Value {
    let (list, not_found) = match args["ids"].as_array() {
        None => (objects.to_vec(), Vec::new()),
        Some(ids) => (
            ids.iter()
                .filter_map(|id| objects.iter().find(|known| known["id"] == *id))
                .cloned()
                .collect(),
            ids.iter()
                .filter(|id| !objects.iter().any(|known| known["id"] == **id))
                .cloned()
                .collect(),
        ),
    };
    json!({
        "accountId": "mail-account", "state": logged_state(log.len()),
        "list": list, "notFound": not_found
    })
}

/// What /changes answers from `log` (RFC 8620 section 5.2): each object
/// that changed since its `sinceState` once, as the first and the last of
/// at most `maxChanges` changes say. States from before `forgotten` changes
/// can't tell theirs. Changes without an id tell nothing, as the states
/// Cyrus moves on when it schedules the alerts of an event don't.
fn logged_changes(
    log: &[(String, Change)],
    forgotten: usize,
    args: &Value,
) -> std::result::Result<Value, Value> {
    let since = args["sinceState"]
        .as_str()
        .and_then(|since| since.strip_prefix('s')?.parse::<usize>().ok())
        .filter(|since| (forgotten..=log.len()).contains(since))
        .ok_or_else(|| json!({"type": "cannotCalculateChanges"}))?;
    let max = args["maxChanges"]
        .as_u64()
        .map_or(usize::MAX, |max| max as usize);
    let end = log.len().min(since.saturating_add(max));
    let mut order = Vec::new();
    let mut seen = HashMap::new();
    for (id, change) in log[since..end].iter().filter(|(id, _)| !id.is_empty()) {
        seen.entry(id.clone())
            .and_modify(|(_, last)| *last = *change)
            .or_insert_with(|| {
                order.push(id.clone());
                (*change, *change)
            });
    }
    let (mut created, mut updated, mut destroyed) = (Vec::new(), Vec::new(), Vec::new());
    for id in order {
        match seen[&id] {
            (Change::Created, Change::Destroyed) => {}
            (_, Change::Destroyed) => destroyed.push(id),
            (Change::Created, _) => created.push(id),
            _ => updated.push(id),
        }
    }
    Ok(json!({
        "accountId": "mail-account", "oldState": logged_state(since),
        "newState": logged_state(end), "hasMoreChanges": end < log.len(),
        "created": created, "updated": updated, "destroyed": destroyed
    }))
}

/// The mock server's contacts (RFC 9610): its address books and cards, and
/// each change to them, which moves its type's state on by one.
#[derive(Default)]
struct MockContacts {
    books: Vec<Value>,
    cards: Vec<Value>,
    book_log: Vec<(String, Change)>,
    card_log: Vec<(String, Change)>,
    /// Card states from before this many changes can't tell their changes.
    forgotten: usize,
    /// Like Cyrus 3.12, a new card names its one address book in
    /// `addressBookId`, and has version 1.0, and the account capability is
    /// from before RFC 9610.
    one_book: bool,
    /// Like Cyrus since, a new card has version 1.0 of RFC 9553, and names
    /// its address books in `addressBookIds` alone.
    version_one: bool,
    /// Like Stalwart, a new card with vCard conversion members at its top
    /// is refused.
    refuse_conversion: bool,
    /// How many more ContactCard/set calls find the cards in another state.
    mismatches: usize,
    /// Fail the next ContactCard/query at this position.
    fail_query_at: Option<usize>,
    /// How many cards ContactCard/set created.
    created: usize,
    /// How many address books AddressBook/set created.
    created_books: usize,
    /// The account capability says the user may not create address books.
    may_not_create: bool,
    /// The SetError AddressBook/set answers every change with.
    refuse_books: Option<Value>,
    /// The name of a contact the server can't take: it turns down a call
    /// that sets it whole.
    refuse_call: Option<&'static str>,
    /// A change the server makes at the next ContactCard/set, before it, as
    /// one its state doesn't tell of.
    before_set: Option<fn(&mut MockContacts)>,
    /// The most cards ContactCard/get sends at once: it refuses more as
    /// requestTooLarge, as a server that limits the size of its answers
    /// does for large cards.
    most_cards_in_get: Option<usize>,
}

impl MockContacts {
    /// Someone shares `book` with the user, with the `cards` in it. Stalwart
    /// and Cyrus tell of the address book as updated, and nothing of cards.
    fn share(&mut self, book: Value, cards: Vec<Value>) {
        let id = book["id"].as_str().unwrap().to_owned();
        self.book_log.push((id, Change::Updated));
        self.books.push(book);
        self.cards.extend(cards);
    }

    /// They stop sharing it: the address book is gone for the user, and
    /// again no change tells of its cards.
    fn unshare(&mut self, id: &str) {
        self.books.retain(|book| book["id"] != id);
        self.cards
            .retain(|card| card["addressBookIds"].get(id).is_none());
        self.book_log.push((id.to_owned(), Change::Destroyed));
    }

    fn put_book(&mut self, book: Value) {
        put_logged(&mut self.books, &mut self.book_log, book);
    }

    fn put_card(&mut self, card: Value) {
        put_logged(&mut self.cards, &mut self.card_log, card);
    }

    fn destroy_card(&mut self, id: &str) {
        self.cards.retain(|card| card["id"] != id);
        self.card_log.push((id.to_owned(), Change::Destroyed));
    }

    /// Destroys an address book. Its cards leave it, and those in no other
    /// one go too, unless `keep_contents` refuses while it has some.
    fn destroy_book(&mut self, id: &str, keep_contents: bool) -> std::result::Result<(), Value> {
        if !self.books.iter().any(|book| book["id"] == id) {
            return Err(json!({"type": "notFound"}));
        }
        let held = self
            .cards
            .iter()
            .filter(|card| card["addressBookIds"].get(id).is_some())
            .cloned()
            .collect::<Vec<_>>();
        if keep_contents && !held.is_empty() {
            return Err(json!({"type": "addressBookHasContents"}));
        }
        for mut card in held {
            card["addressBookIds"].as_object_mut().unwrap().remove(id);
            if card["addressBookIds"].as_object().unwrap().is_empty() {
                self.destroy_card(card["id"].as_str().unwrap());
            } else {
                self.put_card(card);
            }
        }
        self.books.retain(|book| book["id"] != id);
        self.book_log.push((id.to_owned(), Change::Destroyed));
        Ok(())
    }

    /// AddressBook/set as RFC 9610 section 2.3 has it.
    fn set_books(&mut self, args: &Value) -> Value {
        let state = |changes: usize| format!("s{changes}");
        let old_state = state(self.book_log.len());
        let refused = self.refuse_books.clone();
        let (mut created, mut not_created) = (serde_json::Map::new(), serde_json::Map::new());
        let mut creations = HashMap::new();
        for (key, book) in args["create"].as_object().into_iter().flatten() {
            if let Some(error) = &refused {
                not_created.insert(key.clone(), error.clone());
                continue;
            }
            self.created_books += 1;
            let id = format!("book{}", self.created_books);
            let rights =
                json!({"mayRead": true, "mayWrite": true, "mayShare": true, "mayDelete": true});
            let mut book = book.clone();
            book["id"] = json!(id);
            book["isDefault"] = json!(false);
            book["myRights"] = rights.clone();
            for (property, default) in [("sortOrder", json!(0)), ("isSubscribed", json!(true))] {
                if book.get(property).is_none() {
                    book[property] = default;
                }
            }
            self.put_book(book);
            created.insert(
                key.clone(),
                json!({"id": id, "isDefault": false, "myRights": rights}),
            );
            creations.insert(format!("#{key}"), id);
        }
        let (mut updated, mut not_updated) = (serde_json::Map::new(), serde_json::Map::new());
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            if let Some(error) = &refused {
                not_updated.insert(id.clone(), error.clone());
                continue;
            }
            match self.books.iter().find(|book| book["id"] == *id) {
                Some(book) => {
                    let mut book = book.clone();
                    Self::patch(&mut book, patch);
                    self.put_book(book);
                    updated.insert(id.clone(), Value::Null);
                }
                None => {
                    not_updated.insert(id.clone(), json!({"type": "notFound"}));
                }
            }
        }
        let (mut destroyed, mut not_destroyed) = (Vec::new(), serde_json::Map::new());
        let keep_contents = !args["onDestroyRemoveContents"].as_bool().unwrap_or(false);
        for id in args["destroy"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap();
            let outcome = match &refused {
                Some(error) => Err(error.clone()),
                None => self.destroy_book(id, keep_contents),
            };
            match outcome {
                Ok(()) => destroyed.push(id.to_owned()),
                Err(error) => {
                    not_destroyed.insert(id.to_owned(), error);
                }
            }
        }
        // Only after a set that went through, and the changed books are
        // reported.
        let succeeded =
            not_created.is_empty() && not_updated.is_empty() && not_destroyed.is_empty();
        if let Some(chosen) = args["onSuccessSetIsDefault"].as_str().filter(|_| succeeded) {
            let chosen = creations
                .get(chosen)
                .map_or(chosen, String::as_str)
                .to_owned();
            if self.books.iter().any(|book| book["id"] == chosen) {
                for book in self.books.clone() {
                    let is_default = book["id"] == chosen;
                    if book["isDefault"] == is_default {
                        continue;
                    }
                    let id = book["id"].as_str().unwrap().to_owned();
                    let mut book = book.clone();
                    book["isDefault"] = json!(is_default);
                    self.put_book(book);
                    match created.values_mut().find(|created| created["id"] == id) {
                        Some(created) => created["isDefault"] = json!(is_default),
                        None => {
                            updated.insert(id, json!({"isDefault": is_default}));
                        }
                    }
                }
            }
        }
        json!({
            "accountId": "mail-account", "oldState": old_state,
            "newState": state(self.book_log.len()),
            "created": created, "notCreated": not_created,
            "updated": updated, "notUpdated": not_updated,
            "destroyed": destroyed, "notDestroyed": not_destroyed,
        })
    }

    /// A new card, or the SetError that refuses it.
    fn create(&mut self, card: &Value) -> std::result::Result<Value, Value> {
        let invalid = |properties: Vec<String>| json!({"type": "invalidProperties", "properties": properties});
        let mut refused = Vec::new();
        if (self.one_book || self.version_one) && card["version"] != "1.0" {
            refused.push("version".to_owned());
        }
        if self.version_one && card.get("addressBookId").is_some() {
            refused.push("addressBookId".to_owned());
        }
        if !refused.is_empty() {
            return Err(invalid(refused));
        }
        let conversion = card
            .as_object()
            .unwrap()
            .keys()
            .filter(|member| member.starts_with("vCard"))
            .cloned()
            .collect::<Vec<_>>();
        if self.refuse_conversion && !conversion.is_empty() {
            return Err(invalid(conversion));
        }
        if let Some(known) = self.cards.iter().find(|known| known["uid"] == card["uid"]) {
            return Err(json!({
                "type": "invalidProperties", "properties": ["uid"],
                "description": format!("Contact with UID already exists with id {}", known["id"]),
            }));
        }
        self.created += 1;
        let id = format!("new{}", self.created);
        let mut card = card.clone();
        card["id"] = json!(id);
        self.put_card(card);
        Ok(json!({"id": id}))
    }

    /// Applies a PatchObject to a card (RFC 8620 section 5.3).
    fn patch(card: &mut Value, patch: &Value) {
        for (pointer, value) in patch.as_object().unwrap() {
            let tokens = pointer
                .split('/')
                .map(|token| token.replace("~1", "/").replace("~0", "~"))
                .collect::<Vec<_>>();
            let (last, parents) = tokens.split_last().unwrap();
            let mut place = &mut *card;
            for token in parents {
                place = &mut place[token.as_str()];
            }
            let place = place.as_object_mut().unwrap();
            if value.is_null() {
                place.remove(last);
            } else {
                place.insert(last.clone(), value.clone());
            }
        }
    }

    fn set(&mut self, args: &Value) -> std::result::Result<Value, Value> {
        let state = |changes: usize| format!("s{changes}");
        if let Some(change) = self.before_set.take() {
            change(self);
        }
        if let Some(name) = self.refuse_call {
            let sets_it = ["create", "update"]
                .iter()
                .filter_map(|key| args[*key].as_object())
                .flat_map(|objects| objects.values())
                .any(|object| object.to_string().contains(name));
            if sets_it {
                return Err(json!({
                    "type": "invalidArguments", "description": format!("can't take {name}")
                }));
            }
        }
        if let Some(expected) = args["ifInState"].as_str() {
            if self.mismatches > 0 {
                self.mismatches -= 1;
                return Err(json!({"type": "stateMismatch"}));
            }
            if expected != state(self.card_log.len()) {
                return Err(json!({"type": "stateMismatch"}));
            }
        }
        let old_state = state(self.card_log.len());
        let (mut created, mut not_created) = (serde_json::Map::new(), serde_json::Map::new());
        for (key, card) in args["create"].as_object().into_iter().flatten() {
            match self.create(card) {
                Ok(set) => created.insert(key.clone(), set),
                Err(error) => not_created.insert(key.clone(), error),
            };
        }
        let (mut updated, mut not_updated) = (serde_json::Map::new(), serde_json::Map::new());
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            match self.cards.iter().position(|known| known["id"] == *id) {
                Some(index) => {
                    let mut card = self.cards[index].clone();
                    Self::patch(&mut card, patch);
                    self.put_card(card);
                    updated.insert(id.clone(), Value::Null);
                }
                None => {
                    not_updated.insert(id.clone(), json!({"type": "notFound"}));
                }
            }
        }
        let (mut destroyed, mut not_destroyed) = (Vec::new(), serde_json::Map::new());
        for id in args["destroy"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap();
            if self.cards.iter().any(|known| known["id"] == id) {
                self.destroy_card(id);
                destroyed.push(id.to_owned());
            } else {
                not_destroyed.insert(id.to_owned(), json!({"type": "notFound"}));
            }
        }
        Ok(json!({
            "accountId": "mail-account", "oldState": old_state,
            "newState": state(self.card_log.len()),
            "created": created, "notCreated": not_created,
            "updated": updated, "notUpdated": not_updated,
            "destroyed": destroyed, "notDestroyed": not_destroyed,
        }))
    }

    fn answer(&mut self, method: &str, args: &Value) -> std::result::Result<Value, Value> {
        if method == "ContactCard/set" {
            return self.set(args);
        }
        if method == "AddressBook/set" {
            return Ok(self.set_books(args));
        }
        let (objects, log, forgotten) = if method.starts_with("AddressBook/") {
            (&self.books, &self.book_log, 0)
        } else {
            (&self.cards, &self.card_log, self.forgotten)
        };
        let state = |changes: usize| format!("s{changes}");
        let asked = args["ids"].as_array().map(Vec::len);
        if method == "ContactCard/get"
            && asked
                .zip(self.most_cards_in_get)
                .is_some_and(|(asked, most)| asked > most)
        {
            return Err(json!({"type": "requestTooLarge"}));
        }
        Ok(match method.split_once('/').unwrap().1 {
            "get" => logged_get(objects, log, args),
            "changes" => logged_changes(log, forgotten, args)?,
            "query" => {
                let position = args["position"].as_u64().unwrap_or(0) as usize;
                if method == "ContactCard/query" && self.fail_query_at == Some(position) {
                    self.fail_query_at = None;
                    return Err(json!({"type": "serverFail"}));
                }
                // No filter, a uid, or an OR of uids.
                let uids = match &args["filter"] {
                    Value::Null => None,
                    filter => Some(match filter.get("conditions") {
                        Some(conditions) => conditions
                            .as_array()
                            .unwrap()
                            .iter()
                            .map(|condition| condition["uid"].clone())
                            .collect::<Vec<_>>(),
                        None => vec![filter["uid"].clone()],
                    }),
                };
                let mut ids = objects
                    .iter()
                    .filter(|known| {
                        uids.as_ref()
                            .is_none_or(|uids| uids.contains(&known["uid"]))
                    })
                    .map(|known| known["id"].as_str().unwrap())
                    .collect::<Vec<_>>();
                ids.sort_unstable();
                let limit = args["limit"]
                    .as_u64()
                    .map_or(usize::MAX, |limit| limit as usize);
                json!({
                    "accountId": "mail-account", "queryState": state(log.len()),
                    "canCalculateChanges": false, "position": position, "total": ids.len(),
                    "ids": ids.iter().skip(position).take(limit).collect::<Vec<_>>()
                })
            }
            _ => panic!("unexpected {method}"),
        })
    }
}

/// The mock server's calendars (draft-ietf-jmap-calendars): its calendars
/// and events, and each change to them, which moves its type's state on by
/// one.
#[derive(Default)]
struct MockCalendars {
    calendars: Vec<Value>,
    events: Vec<Value>,
    calendar_log: Vec<(String, Change)>,
    event_log: Vec<(String, Change)>,
    /// Event states from before this many changes can't tell their changes.
    forgotten: usize,
    /// Like Cyrus 3.12, whose events are of the drafts before JSCalendar
    /// 2.0, CalendarEvent/get refuses to be asked for `version`.
    no_version: bool,
    /// Like Cyrus, CalendarEvent/query answers that every page is at
    /// position 0.
    position_zero: bool,
    /// Changes another app makes while a listing pages: the next one comes
    /// before each CalendarEvent/query of a page past the first.
    meanwhile: std::collections::VecDeque<fn(&mut MockCalendars)>,
    /// How many CalendarEvent/set calls in a state are refused next as if
    /// the events had changed.
    mismatches: usize,
    /// Like Cyrus, members of other vendors (with a colon in their names)
    /// are refused in new events.
    refuse_vendor: bool,
    /// The SetError every change gets, as from a server that won't take
    /// them.
    refuse: Option<Value>,
    /// The title of an event the server can't take: it turns down a call
    /// that sets it whole.
    refuse_call: Option<&'static str>,
    /// A change the server makes at the next CalendarEvent/set, before it,
    /// as one its state doesn't tell of.
    before_set: Option<fn(&mut MockCalendars)>,
    created: usize,
    /// The user's participant identities (draft section 3), none when the
    /// server doesn't know ParticipantIdentity/get.
    identities: Option<Vec<Value>>,
    /// The SetError of every change the server is asked to send the
    /// scheduling messages of, as Stalwart's when it can't reach a guest
    /// (noSupportedScheduleMethods) or doesn't schedule (forbidden).
    refuse_scheduling: Option<Value>,
    /// How many calendars Calendar/set created.
    created_calendars: usize,
    /// The account capability says the user may not create calendars.
    may_not_create: bool,
    /// The SetError Calendar/set answers every change with.
    refuse_calendars: Option<Value>,
    /// The most events CalendarEvent/get sends at once: it refuses more as
    /// requestTooLarge, as a server that limits the size of its answers
    /// does for large events.
    most_events_in_get: Option<usize>,
}

impl MockCalendars {
    /// Someone shares `calendar` with the user, with the `events` in it.
    /// Stalwart and Cyrus tell of the calendar as updated, and nothing of
    /// events.
    fn share(&mut self, calendar: Value, events: Vec<Value>) {
        let id = calendar["id"].as_str().unwrap().to_owned();
        self.calendar_log.push((id, Change::Updated));
        self.calendars.push(calendar);
        self.events.extend(events);
    }

    /// They stop sharing it: the calendar is gone for the user, and again
    /// no change tells of its events.
    fn unshare(&mut self, id: &str) {
        self.calendars.retain(|calendar| calendar["id"] != id);
        self.events
            .retain(|event| event["calendarIds"].get(id).is_none());
        self.calendar_log.push((id.to_owned(), Change::Destroyed));
    }

    fn put_calendar(&mut self, calendar: Value) {
        put_logged(&mut self.calendars, &mut self.calendar_log, calendar);
    }

    fn put_event(&mut self, event: Value) {
        put_logged(&mut self.events, &mut self.event_log, event);
    }

    fn destroy_event(&mut self, id: &str) {
        self.events.retain(|event| event["id"] != id);
        self.event_log.push((id.to_owned(), Change::Destroyed));
    }

    /// Destroys a calendar. Its events leave it, and those in no other one
    /// go too, unless `keep_events` refuses while it has some (draft
    /// section 4.3).
    fn destroy_calendar(&mut self, id: &str, keep_events: bool) -> std::result::Result<(), Value> {
        if !self.calendars.iter().any(|calendar| calendar["id"] == id) {
            return Err(json!({"type": "notFound"}));
        }
        let held = self
            .events
            .iter()
            .filter(|event| event["calendarIds"].get(id).is_some())
            .cloned()
            .collect::<Vec<_>>();
        if keep_events && !held.is_empty() {
            return Err(json!({"type": "calendarHasEvent"}));
        }
        for mut event in held {
            event["calendarIds"].as_object_mut().unwrap().remove(id);
            if event["calendarIds"].as_object().unwrap().is_empty() {
                self.destroy_event(event["id"].as_str().unwrap());
            } else {
                self.put_event(event);
            }
        }
        self.calendars.retain(|calendar| calendar["id"] != id);
        self.calendar_log.push((id.to_owned(), Change::Destroyed));
        Ok(())
    }

    /// Calendar/set as the draft's section 4.3 has it.
    fn set_calendars(&mut self, args: &Value) -> Value {
        let old_state = logged_state(self.calendar_log.len());
        let refused = self.refuse_calendars.clone();
        let (mut created, mut not_created) = (serde_json::Map::new(), serde_json::Map::new());
        let mut creations = HashMap::new();
        for (key, calendar) in args["create"].as_object().into_iter().flatten() {
            if let Some(error) = &refused {
                not_created.insert(key.clone(), error.clone());
                continue;
            }
            self.created_calendars += 1;
            let id = format!("cal{}", self.created_calendars);
            let rights = json!({
                "mayReadFreeBusy": true, "mayReadItems": true, "mayWriteAll": true,
                "mayWriteOwn": true, "mayUpdatePrivate": true, "mayRSVP": true,
                "mayAdmin": true, "mayDelete": true
            });
            let mut calendar = calendar.clone();
            calendar["id"] = json!(id);
            calendar["isDefault"] = json!(false);
            calendar["myRights"] = rights.clone();
            for (property, default) in [
                ("sortOrder", json!(0)),
                ("isSubscribed", json!(true)),
                ("isVisible", json!(true)),
            ] {
                if calendar.get(property).is_none() {
                    calendar[property] = default;
                }
            }
            self.put_calendar(calendar);
            created.insert(
                key.clone(),
                json!({"id": id, "isDefault": false, "myRights": rights}),
            );
            creations.insert(format!("#{key}"), id);
        }
        let (mut updated, mut not_updated) = (serde_json::Map::new(), serde_json::Map::new());
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            if let Some(error) = &refused {
                not_updated.insert(id.clone(), error.clone());
                continue;
            }
            match self.calendars.iter().find(|calendar| calendar["id"] == *id) {
                Some(calendar) => {
                    let mut calendar = calendar.clone();
                    MockContacts::patch(&mut calendar, patch);
                    self.put_calendar(calendar);
                    updated.insert(id.clone(), Value::Null);
                }
                None => {
                    not_updated.insert(id.clone(), json!({"type": "notFound"}));
                }
            }
        }
        let (mut destroyed, mut not_destroyed) = (Vec::new(), serde_json::Map::new());
        let keep_events = !args["onDestroyRemoveEvents"].as_bool().unwrap_or(false);
        for id in args["destroy"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap();
            let outcome = match &refused {
                Some(error) => Err(error.clone()),
                None => self.destroy_calendar(id, keep_events),
            };
            match outcome {
                Ok(()) => destroyed.push(id.to_owned()),
                Err(error) => {
                    not_destroyed.insert(id.to_owned(), error);
                }
            }
        }
        // Only after a set that went through, and the changed calendars
        // are reported. A calendar the server doesn't have stays as it is,
        // as does its default.
        let succeeded =
            not_created.is_empty() && not_updated.is_empty() && not_destroyed.is_empty();
        if let Some(chosen) = args["onSuccessSetIsDefault"].as_str().filter(|_| succeeded) {
            let chosen = creations
                .get(chosen)
                .map_or(chosen, String::as_str)
                .to_owned();
            if self
                .calendars
                .iter()
                .any(|calendar| calendar["id"] == chosen)
            {
                for calendar in self.calendars.clone() {
                    let is_default = calendar["id"] == chosen;
                    if calendar["isDefault"] == is_default {
                        continue;
                    }
                    let id = calendar["id"].as_str().unwrap().to_owned();
                    let mut calendar = calendar.clone();
                    calendar["isDefault"] = json!(is_default);
                    self.put_calendar(calendar);
                    match created.values_mut().find(|created| created["id"] == id) {
                        Some(created) => created["isDefault"] = json!(is_default),
                        None => {
                            updated.insert(id, json!({"isDefault": is_default}));
                        }
                    }
                }
            }
        }
        json!({
            "accountId": "mail-account", "oldState": old_state,
            "newState": logged_state(self.calendar_log.len()),
            "created": created, "notCreated": not_created,
            "updated": updated, "notUpdated": not_updated,
            "destroyed": destroyed, "notDestroyed": not_destroyed,
        })
    }

    /// Moves the state of events on with no change to tell, as Cyrus does
    /// when it schedules the alerts of an event.
    fn drift(&mut self) {
        self.event_log.push((String::new(), Change::Updated));
    }

    /// CalendarEvent/set as both servers answer it: in the state asked
    /// for, with patches whose parents exist, one event of a uid, and what
    /// they set themselves (draft section 5.9): the id, the sequence on
    /// every change, as Stalwart counts it, and the account's address as
    /// the organizer's of a new meeting.
    fn set(&mut self, args: &Value) -> std::result::Result<Value, Value> {
        if let Some(change) = self.before_set.take() {
            change(self);
        }
        if let Some(title) = self.refuse_call {
            let sets_it = ["create", "update"]
                .iter()
                .filter_map(|key| args[*key].as_object())
                .flat_map(|objects| objects.values())
                .any(|object| object["title"] == title);
            if sets_it {
                return Err(json!({
                    "type": "invalidArguments", "description": format!("can't take {title}")
                }));
            }
        }
        if let Some(expected) = args["ifInState"].as_str() {
            if self.mismatches > 0 {
                self.mismatches -= 1;
                return Err(json!({"type": "stateMismatch"}));
            }
            if expected != logged_state(self.event_log.len()) {
                return Err(json!({"type": "stateMismatch"}));
            }
        }
        let mut answer = json!({
            "accountId": "mail-account", "oldState": logged_state(self.event_log.len()),
            "created": {}, "notCreated": {}, "updated": {}, "notUpdated": {},
            "destroyed": [], "notDestroyed": {},
        });
        let unscheduled = match &self.refuse_scheduling {
            Some(error) if args["sendSchedulingMessages"] == true => Err(error.clone()),
            _ => Ok(()),
        };
        for (key, event) in args["create"].as_object().into_iter().flatten() {
            match unscheduled.clone().and_then(|()| self.create(event)) {
                Ok(set) => answer["created"][key] = set,
                Err(error) => answer["notCreated"][key] = error,
            }
        }
        for (id, patch) in args["update"].as_object().into_iter().flatten() {
            match unscheduled.clone().and_then(|()| self.update(id, patch)) {
                Ok(set) => answer["updated"][id] = set,
                Err(error) => answer["notUpdated"][id] = error,
            }
        }
        for id in args["destroy"].as_array().into_iter().flatten() {
            let id = id.as_str().unwrap();
            if let Err(error) = &unscheduled {
                answer["notDestroyed"][id] = error.clone();
            } else if let Some(error) = &self.refuse {
                answer["notDestroyed"][id] = error.clone();
            } else if self.events.iter().any(|known| known["id"] == id) {
                self.destroy_event(id);
                answer["destroyed"].as_array_mut().unwrap().push(json!(id));
            } else {
                answer["notDestroyed"][id] = json!({"type": "notFound"});
            }
        }
        answer["newState"] = json!(logged_state(self.event_log.len()));
        Ok(answer)
    }

    fn create(&mut self, event: &Value) -> std::result::Result<Value, Value> {
        if let Some(error) = &self.refuse {
            return Err(error.clone());
        }
        let vendor = event
            .as_object()
            .unwrap()
            .keys()
            .filter(|member| member.contains(':'))
            .cloned()
            .collect::<Vec<_>>();
        if self.refuse_vendor && !vendor.is_empty() {
            return Err(json!({"type": "invalidProperties", "properties": vendor}));
        }
        if self.events.iter().any(|known| known["uid"] == event["uid"]) {
            return Err(json!({"type": "invalidProperties", "properties": ["uid"]}));
        }
        self.created += 1;
        let set = json!({"id": format!("new{}", self.created), "sequence": 0});
        let mut event = event.clone();
        for (member, value) in set.as_object().unwrap() {
            event[member] = value.clone();
        }
        event["isOrigin"] = json!(true);
        event["isDraft"] = json!(false);
        if event.get("useDefaultAlerts").is_none() {
            event["useDefaultAlerts"] = json!(false);
        }
        if event.get("participants").is_some() && event.get("organizerCalendarAddress").is_none() {
            event["organizerCalendarAddress"] = json!("mailto:me@test.dev");
        }
        self.put_event(event);
        Ok(set)
    }

    fn update(&mut self, id: &str, patch: &Value) -> std::result::Result<Value, Value> {
        if let Some(error) = &self.refuse {
            return Err(error.clone());
        }
        let Some(known) = self.events.iter().find(|known| known["id"] == id) else {
            return Err(json!({"type": "notFound"}));
        };
        let mut event = known.clone();
        for (pointer, value) in patch.as_object().unwrap() {
            let tokens = pointer
                .split('/')
                .map(|token| token.replace("~1", "/").replace("~0", "~"))
                .collect::<Vec<_>>();
            let (last, parents) = tokens.split_last().unwrap();
            let mut place = &mut event;
            for token in parents {
                place = match place.get_mut(token.as_str()) {
                    Some(next) if next.is_object() => next,
                    _ => return Err(json!({"type": "invalidPatch", "description": pointer})),
                };
            }
            let place = place.as_object_mut().unwrap();
            if value.is_null() {
                place.remove(last);
            } else {
                place.insert(last.clone(), value.clone());
            }
        }
        let sequence = event["sequence"].as_u64().unwrap_or(0) + 1;
        event["sequence"] = json!(sequence);
        self.put_event(event);
        Ok(json!({"sequence": sequence}))
    }

    fn answer(&mut self, method: &str, args: &Value) -> std::result::Result<Value, Value> {
        if method == "ParticipantIdentity/get" {
            let Some(identities) = &self.identities else {
                return Err(json!({"type": "unknownMethod"}));
            };
            return Ok(json!({
                "accountId": "mail-account", "state": "identities-1",
                "list": identities, "notFound": []
            }));
        }
        if method == "CalendarEvent/query" {
            return Ok(self.query(args));
        }
        if method == "CalendarEvent/set" {
            return self.set(args);
        }
        if method == "Calendar/set" {
            return Ok(self.set_calendars(args));
        }
        let (objects, log, forgotten) = if method.starts_with("CalendarEvent/") {
            (&self.events, &self.event_log, self.forgotten)
        } else {
            (&self.calendars, &self.calendar_log, 0)
        };
        match method.split_once('/').unwrap().1 {
            "get" => {
                let properties = args["properties"].as_array();
                let version = json!("version");
                if self.no_version && properties.is_some_and(|asked| asked.contains(&version)) {
                    return Err(json!({"type": "invalidArguments", "arguments": ["properties"]}));
                }
                let asked = args["ids"].as_array().map(Vec::len);
                if method == "CalendarEvent/get"
                    && asked
                        .zip(self.most_events_in_get)
                        .is_some_and(|(asked, most)| asked > most)
                {
                    return Err(json!({"type": "requestTooLarge"}));
                }
                let mut answer = logged_get(objects, log, args);
                // Only the properties asked for, and the id (RFC 8620
                // section 5.1).
                if let Some(properties) = properties {
                    for object in answer["list"].as_array_mut().unwrap() {
                        object
                            .as_object_mut()
                            .unwrap()
                            .retain(|name, _| name == "id" || properties.contains(&json!(name)));
                    }
                }
                Ok(answer)
            }
            "changes" => logged_changes(log, forgotten, args),
            _ => panic!("unexpected {method}"),
        }
    }

    /// CalendarEvent/query without a filter: every event, in the order they
    /// came, as Cyrus and Stalwart list them.
    fn query(&mut self, args: &Value) -> Value {
        let position = args["position"].as_u64().unwrap_or(0) as usize;
        if position > 0
            && let Some(change) = self.meanwhile.pop_front()
        {
            change(self);
        }
        let limit = args["limit"]
            .as_u64()
            .map_or(usize::MAX, |limit| limit as usize);
        let ids = self
            .events
            .iter()
            .map(|event| event["id"].clone())
            .collect::<Vec<_>>();
        json!({
            "accountId": "mail-account", "queryState": logged_state(self.event_log.len()),
            "canCalculateChanges": false,
            "position": if self.position_zero { 0 } else { position },
            "total": ids.len(),
            "ids": ids.iter().skip(position).take(limit).collect::<Vec<_>>()
        })
    }
}

fn apply_patch(place: &mut Value, patch: &Value) {
    let key = |property: &str, key: &str| match property {
        "keywords" => key.to_lowercase(),
        _ => key.to_owned(),
    };
    for (path, value) in patch.as_object().into_iter().flatten() {
        let (property, item) = match path.split_once('/') {
            Some((property, item)) => (property, Some(item)),
            None => (path.as_str(), None),
        };
        if property != "mailboxIds" && property != "keywords" {
            continue;
        }
        match item {
            Some(item) => {
                if !place[property].is_object() {
                    place[property] = json!({});
                }
                let set = place[property].as_object_mut().unwrap();
                if value == &json!(true) {
                    set.insert(key(property, item), json!(true));
                } else {
                    set.remove(&key(property, item));
                }
            }
            None => {
                place[property] = value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(item, set)| (key(property, item), set.clone()))
                    .collect::<serde_json::Map<_, _>>()
                    .into();
            }
        }
    }
}

/// The Email/set a server makes after an EmailSubmission/set (RFC 8621
/// section 7.5), for the `onSuccessUpdateEmail` and `onSuccessDestroyEmail`
/// of the submissions `answer` reports created or updated. Each names one by
/// its id, or as `#` and its creation id.
fn implicit_email_set(
    method: &str,
    arguments: &Value,
    answer: &Value,
    submissions: &[Value],
) -> Option<Value> {
    if method != "EmailSubmission/set" {
        return None;
    }
    let email_of = |reference: &str| match reference.strip_prefix('#') {
        Some(create_id) => {
            answer["created"].get(create_id)?;
            arguments["create"][create_id]["emailId"]
                .as_str()
                .map(str::to_owned)
        }
        None => {
            answer["updated"].get(reference)?;
            submissions
                .iter()
                .find(|submission| submission["id"] == reference)?["emailId"]
                .as_str()
                .map(str::to_owned)
        }
    };
    let update = arguments["onSuccessUpdateEmail"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(reference, patch)| Some((email_of(reference)?, patch.clone())))
        .collect::<serde_json::Map<_, _>>();
    let destroy = arguments["onSuccessDestroyEmail"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|reference| email_of(reference.as_str()?))
        .collect::<Vec<_>>();
    (!update.is_empty() || !destroy.is_empty())
        .then(|| json!({"accountId": arguments["accountId"], "update": update, "destroy": destroy}))
}

/// The original fixed server: one Email/get object per page, with an
/// optional failure on a later page.
async fn server(
    emails: Vec<Value>,
    changes: Option<Value>,
    fail_on: Option<(&'static str, Arc<AtomicBool>)>,
) -> (ConnectedClient, tokio::task::JoinHandle<()>) {
    let mock = MockJmap {
        emails,
        changes,
        fail_on,
        ..MockJmap::default()
    }
    .start()
    .await;
    (mock.connected, mock.task)
}

/// Sync as a worker that started after all this mail arrived, so none of it
/// notifies.
async fn run_sync(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connected: &ConnectedClient,
) -> Result<()> {
    run_live_sync(ctx, config, connected, i64::MAX).await
}

async fn run_live_sync(
    ctx: &SyncCtx,
    config: &AccountConfig,
    connected: &ConnectedClient,
    live_since: i64,
) -> Result<()> {
    tokio::time::timeout(
        Duration::from_secs(10),
        sync_emails(ctx, config, connected, live_since),
    )
    .await
    .expect("sync timed out")
}

/// Reply-To is kept with the message, and read again when the message
/// changes, which fills it in for mail stored before it was kept (#767).
#[tokio::test]
async fn reply_to_is_kept_with_the_message() {
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(1,'state-0')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let desk = json!([{"name": "Desk", "email": "desk@mail.example"}]);
    let mut named = email("named", "conversation-named");
    named["replyTo"] = desk.clone();
    let plain = email("plain", "conversation-plain");
    let changes = json!({"created": ["named", "plain"], "updated": [], "destroyed": []});
    let (connected, task) = server(vec![named, plain], Some(changes), None).await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    let stored = || {
        ctx.db.read(|conn| {
            Ok(conn
                .prepare("SELECT jmap_id, reply_to FROM messages ORDER BY jmap_id")?
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
    };
    let kept = Some(r#"[{"name":"Desk","email":"desk@mail.example"}]"#.to_owned());
    assert_eq!(
        stored().await.unwrap(),
        [
            ("named".to_owned(), kept.clone()),
            ("plain".to_owned(), None)
        ]
    );

    // The row stored without it takes it when the message changes.
    let mut plain = email("plain", "conversation-plain");
    plain["replyTo"] = desk;
    plain["keywords"] = json!({"$seen": true});
    let changes = json!({"created": [], "updated": ["plain"], "destroyed": []});
    let (connected, task) = server(vec![plain], Some(changes), None).await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    assert_eq!(
        stored().await.unwrap(),
        [
            ("named".to_owned(), kept.clone()),
            ("plain".to_owned(), kept)
        ]
    );
}

/// Mail another app scheduled waits in the server's Scheduled mailbox with
/// no `$draft`, as Fastmail schedules it: a draft here, at home in Scheduled
/// even with a label, and never unread mail.
#[tokio::test]
async fn mail_in_scheduled_is_a_draft_at_home_there() {
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(1,'state-0');
                 INSERT INTO folders (id, account_id, path, role, jmap_id)
                   VALUES (2, 1, 'Projects', NULL, 'projects-remote'),
                          (3, 1, 'Scheduled', 'scheduled', 'scheduled-remote');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut waiting = email("waiting", "conversation-waiting");
    waiting["mailboxIds"] = json!({"scheduled-remote": true});
    waiting["keywords"] = json!({"$seen": true});
    let mut labelled = email("labelled", "conversation-labelled");
    labelled["mailboxIds"] = json!({"projects-remote": true, "scheduled-remote": true});
    let changes = json!({"created": ["waiting", "labelled"], "updated": [], "destroyed": []});
    let (connected, task) = server(vec![waiting, labelled], Some(changes), None).await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();

    let stored = ctx
        .db
        .read(|conn| {
            Ok(conn
                .prepare(
                    "SELECT m.jmap_id, m.folder_id, m.is_draft, t.unread_count
                     FROM messages m JOIN threads t ON t.id = m.thread_id
                     WHERE m.jmap_id IS NOT NULL ORDER BY m.jmap_id",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        stored,
        [
            ("labelled".to_owned(), 3, true, 0),
            ("waiting".to_owned(), 3, true, 0)
        ]
    );
}

#[tokio::test]
async fn a_blocked_senders_new_mail_goes_to_spam_unannounced() {
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(1,'state-0');
                 INSERT INTO folders (id, account_id, path, role, jmap_id)
                   VALUES (2, 1, 'Junk', 'spam', 'junk-remote');",
            )?;
            repo::blocked::block(conn, "sender@mail.example", 0)?;
            Ok(())
        })
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let mut friend = received(email("friend", "conversation-friend"), now);
    friend["from"] = json!([{"name": "Friend", "email": "friend@mail.example"}]);
    let emails = vec![
        received(email("blocked", "conversation-blocked"), now),
        friend,
    ];
    let changes = json!({"created": ["blocked", "friend"], "updated": [], "destroyed": []});
    let (connected, task) = server(emails, Some(changes), None).await;
    run_live_sync(&ctx, &config, &connected, now.timestamp_millis() - 60_000)
        .await
        .unwrap();
    task.abort();

    ctx.db
        .read(|conn| {
            let placed = |jmap_id: &str| -> rusqlite::Result<(i64, Vec<i64>)> {
                let (id, folder_id): (i64, i64) = conn.query_row(
                    "SELECT id, folder_id FROM messages WHERE jmap_id = ?1",
                    [jmap_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let mut stmt = conn.prepare(
                    "SELECT folder_id FROM message_folders WHERE message_id = ?1 ORDER BY folder_id",
                )?;
                let mailboxes = stmt
                    .query_map([id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<i64>>>()?;
                Ok((folder_id, mailboxes))
            };
            // Its mailboxes were in place before it moved, so it left the
            // inbox in all of them.
            assert_eq!(placed("blocked")?, (2, vec![2]));
            assert_eq!(placed("friend")?, (1, vec![1]));
            let pending: Vec<String> = conn
                .prepare("SELECT kind FROM pending_actions")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(pending, ["spam"]);
            let notified: Vec<String> = conn
                .prepare(
                    "SELECT m.jmap_id FROM notification_outbox o
                     JOIN messages m ON m.id = o.message_id",
                )?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(notified, ["friend"]);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn rules_sort_new_mail_but_not_what_a_first_sync_finds() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role, jmap_id)
                 VALUES (3, 1, 'Lists', NULL, 'lists-remote')",
                [],
            )?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(1),
                    name: "Lists".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::From,
                        header: String::new(),
                        op: RuleOp::Is,
                        value: "sender@mail.example".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: 3 }],
                    stop: false,
                },
                0,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let folder_of = |jmap_id: &'static str| {
        let ctx = ctx.clone();
        async move {
            ctx.db
                .read(move |conn| {
                    Ok(repo::messages::by_jmap_id(conn, 1, jmap_id)?
                        .and_then(|message| message.folder_id))
                })
                .await
                .unwrap()
        }
    };
    let (connected, task) = server(vec![email("old", "conversation-old")], None, None).await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    assert_eq!(folder_of("old").await, Some(1));

    let changes = json!({"created": ["new"], "updated": [], "destroyed": []});
    let (connected, task) = server(
        vec![
            email("old", "conversation-old"),
            email("new", "conversation-new"),
        ],
        Some(changes),
        None,
    )
    .await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    assert_eq!(folder_of("old").await, Some(1));
    assert_eq!(folder_of("new").await, Some(3));
}

#[tokio::test]
async fn rules_on_the_body_fetch_it_with_the_new_mail() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(1,'state-0');
                 INSERT INTO folders (id, account_id, path, role, jmap_id)
                   VALUES (3, 1, 'Lists', NULL, 'lists-remote');",
            )?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(1),
                    name: "Bodies".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::Body,
                        header: String::new(),
                        op: RuleOp::Contains,
                        // What the stand-in server sends as every body.
                        value: "body".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: 3 }],
                    stop: false,
                },
                0,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let changes = json!({"created": ["new"], "updated": [], "destroyed": []});
    let (connected, task) = server(
        vec![received(email("new", "conversation-new"), now)],
        Some(changes),
        None,
    )
    .await;
    run_live_sync(&ctx, &config, &connected, now.timestamp_millis() - 60_000)
        .await
        .unwrap();
    task.abort();
    ctx.db
        .read(|conn| {
            let message = repo::messages::by_jmap_id(conn, 1, "new")?.unwrap();
            assert_eq!(message.folder_id, Some(3));
            assert_eq!(message.body_state, "cached");
            let notified: i64 =
                conn.query_row("SELECT COUNT(*) FROM notification_outbox", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(notified, 0);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn live_inbox_arrivals_queue_notifications() {
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO jmap_sync_state(account_id,email_state) VALUES(1,'state-0')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let now = chrono::Utc::now();
    let mut read = received(email("read", "conversation-read"), now);
    read["keywords"] = json!({"$seen": true});
    let mut robot = received(email("robot", "conversation-robot"), now);
    robot["from"] = json!([{"name": "Alerts", "email": "notifications@mail.example"}]);
    let emails = vec![
        received(email("person", "conversation-person"), now),
        read,
        robot,
        received(
            email("caught-up", "conversation-caught-up"),
            now - chrono::Duration::minutes(10),
        ),
    ];
    let changes = json!({
        "created": ["person", "read", "robot", "caught-up"], "updated": [], "destroyed": []
    });
    let (connected, task) = server(emails, Some(changes), None).await;
    let mut events = ctx.bus.subscribe();
    run_live_sync(&ctx, &config, &connected, now.timestamp_millis() - 60_000)
        .await
        .unwrap();
    task.abort();

    // Only mail that arrived after the worker started, unread, is new; mail
    // from a robot notifies without a sound.
    let queued = ctx
        .db
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.jmap_id, o.audible FROM notification_outbox o
                 JOIN messages m ON m.id = o.message_id ORDER BY o.id",
            )?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    assert_eq!(
        queued,
        vec![("person".to_owned(), true), ("robot".to_owned(), false)]
    );
    let mut woken = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::MailNew { thread_ids, .. } = event {
            woken.extend(thread_ids);
        }
    }
    assert_eq!(
        woken.len(),
        2,
        "every queued notification wakes the dispatcher"
    );
}

#[tokio::test]
async fn replacement_message_preserves_conversation_and_snooze() {
    for not_found in [false, true] {
        let (_dir, ctx, config) = fixture().await;
        let wake_at = now_ms() + 86_400_000;
        let original_thread = seed_snoozed_thread(&ctx, wake_at).await;
        let changes = if not_found {
            // Email/changes reports an update, but the message disappears
            // before its Email/get page. Its replacement is on the next page.
            json!({"created": ["replacement-message"], "updated": ["old-message"], "destroyed": []})
        } else {
            json!({"created": ["replacement-message"], "updated": [], "destroyed": ["old-message"]})
        };
        let (connected, task) = server(
            vec![email("replacement-message", "remote-conversation")],
            Some(changes),
            None,
        )
        .await;
        run_sync(&ctx, &config, &connected).await.unwrap();
        task.abort();
        assert_eq!(
            snoozed_thread(&ctx).await,
            (Some(original_thread), Some(wake_at))
        );
        ctx.db
            .read(move |conn| {
                assert!(repo::messages::by_jmap_id(conn, 1, "old-message")?.is_none());
                let replacement =
                    repo::messages::by_jmap_id(conn, 1, "replacement-message")?.unwrap();
                assert_eq!(replacement.thread_id, Some(original_thread));
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            saved_email_state(&ctx, 1).await.unwrap(),
            Some("state-1".into())
        );
    }
}

#[tokio::test]
async fn interrupted_incremental_sync_defers_deletions_until_retry_finishes() {
    let (dir, ctx, config) = fixture().await;
    let wake_at = now_ms() + 86_400_000;
    let original_thread = seed_snoozed_thread(&ctx, wake_at).await;
    let raw_path = dir.path().join("old-message.eml");
    tokio::fs::write(&raw_path, b"Example cached message")
        .await
        .unwrap();
    let stored_path = raw_path.to_string_lossy().into_owned();
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET raw_path=?1 WHERE jmap_id='old-message'",
                [stored_path],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let (connected, task) = server(
        vec![
            email("email-a", "another-thread"),
            email("email-b", "remote-conversation"),
        ],
        Some(
            json!({"created": ["email-a", "email-b"], "updated": [], "destroyed": ["old-message"]}),
        ),
        Some(("email-b", fail.clone())),
    )
    .await;
    assert!(run_sync(&ctx, &config, &connected).await.is_err());
    assert_eq!(
        saved_email_state(&ctx, 1).await.unwrap(),
        Some("state-0".into())
    );
    assert_eq!(
        snoozed_thread(&ctx).await,
        (Some(original_thread), Some(wake_at))
    );
    assert!(raw_path.exists());
    ctx.db
        .read(|conn| {
            assert!(repo::messages::by_jmap_id(conn, 1, "old-message")?.is_some());
            assert!(repo::messages::by_jmap_id(conn, 1, "email-a")?.is_some());
            assert!(repo::messages::by_jmap_id(conn, 1, "email-b")?.is_none());
            Ok(())
        })
        .await
        .unwrap();
    fail.store(false, Ordering::SeqCst);
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    assert_eq!(
        snoozed_thread(&ctx).await,
        (Some(original_thread), Some(wake_at))
    );
    assert_eq!(
        saved_email_state(&ctx, 1).await.unwrap(),
        Some("state-1".into())
    );
    assert!(!raw_path.exists());
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::by_jmap_id(conn, 1, "old-message")?.is_none());
            assert_eq!(
                repo::messages::by_jmap_id(conn, 1, "email-b")?
                    .unwrap()
                    .thread_id,
                Some(original_thread)
            );
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            assert_eq!(count, 2);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn first_sync_publishes_pages_and_retries_without_duplicates() {
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            let (thread, message) =
                crate::db::testutil::seed_message(conn, "sender@mail.example", "Stale", false);
            conn.execute(
                "UPDATE threads SET jmap_id='remote-stale-thread' WHERE id=?1",
                [thread],
            )?;
            repo::messages::set_jmap_remote(
                conn,
                message,
                "remote-stale-message",
                Some("stale-blob"),
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let fail = Arc::new(AtomicBool::new(true));
    let (connected, task) = server(
        vec![email("email-a", "thread-a"), email("email-b", "thread-b")],
        None,
        Some(("email-b", fail.clone())),
    )
    .await;
    assert!(run_sync(&ctx, &config, &connected).await.is_err());
    assert_eq!(saved_email_state(&ctx, 1).await.unwrap(), None);
    ctx.db
        .read(|conn| {
            assert!(repo::messages::by_jmap_id(conn, 1, "email-a")?.is_some());
            assert!(repo::messages::by_jmap_id(conn, 1, "email-b")?.is_none());
            assert!(repo::messages::by_jmap_id(conn, 1, "remote-stale-message")?.is_some());
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::MailUpdated { .. }
    ));
    fail.store(false, Ordering::SeqCst);
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    assert_eq!(
        saved_email_state(&ctx, 1).await.unwrap(),
        Some("state-0".into())
    );
    ctx.db
        .read(|conn| {
            let counts: (i64, i64) = conn.query_row(
                "SELECT COUNT(*), COUNT(DISTINCT jmap_id) FROM messages",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert_eq!(counts, (2, 2));
            assert!(repo::messages::by_jmap_id(conn, 1, "remote-stale-message")?.is_none());
            assert!(repo::threads::by_jmap_id(conn, 1, "remote-stale-thread")?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn previews_are_stored_on_one_line() {
    let (_dir, ctx, config) = fixture().await;
    let mut message = email("multi-line", "remote-conversation");
    message["preview"] = json!("\nDear Partner,\r\n\n  As previously reported");
    let (connected, task) = server(vec![message], None, None).await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    let snippet: String = ctx
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT snippet FROM messages WHERE jmap_id = 'multi-line'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(snippet, "Dear Partner, As previously reported");
}

#[tokio::test]
async fn references_are_kept_in_the_order_a_reply_passes_them_on() {
    let (_dir, ctx, config) = fixture().await;
    let mut message = email("answer", "remote-conversation");
    message["references"] = json!(["root@mail.example", "alpha@mail.example"]);
    message["inReplyTo"] = json!(["other@mail.example"]);
    let (connected, task) = server(vec![message], None, None).await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    let (references, _) = ctx
        .db
        .read(|conn| {
            let id: i64 = conn.query_row(
                "SELECT id FROM messages WHERE jmap_id = 'answer'",
                [],
                |row| row.get(0),
            )?;
            repo::messages::reply_headers(conn, id)
        })
        .await
        .unwrap();
    assert_eq!(
        references,
        [
            "root@mail.example",
            "alpha@mail.example",
            "other@mail.example",
            "answer@mail.example"
        ]
    );
}

#[tokio::test]
async fn destroyed_only_sync_removes_empty_conversation() {
    let (_dir, ctx, config) = fixture().await;
    seed_snoozed_thread(&ctx, now_ms() + 86_400_000).await;
    let (connected, task) = server(
        Vec::new(),
        Some(json!({"created": [], "updated": [], "destroyed": ["old-message"]})),
        None,
    )
    .await;
    run_sync(&ctx, &config, &connected).await.unwrap();
    task.abort();
    assert_eq!(snoozed_thread(&ctx).await, (None, None));
    assert_eq!(
        saved_email_state(&ctx, 1).await.unwrap(),
        Some("state-1".into())
    );
    ctx.db
        .read(|conn| {
            assert!(repo::messages::by_jmap_id(conn, 1, "old-message")?.is_none());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn requests_declare_only_advertised_capabilities() {
    let (connected, task) = server(Vec::new(), None, None).await;
    let request = connected.request();
    let using = request
        .using
        .iter()
        .map(|capability| capability.as_ref())
        .collect::<Vec<_>>();
    assert_eq!(
        using,
        [
            client::CORE_CAPABILITY,
            client::MAIL_CAPABILITY,
            client::SUBMISSION_CAPABILITY
        ]
    );
    task.abort();
}

fn with_attachment(mut email: Value, size: i64, received_at: &str) -> Value {
    let id = email["id"].as_str().unwrap().to_owned();
    email["hasAttachment"] = json!(true);
    email["size"] = json!(size);
    email["receivedAt"] = json!(received_at);
    email["attachments"] = json!([{
        "partId": "2", "blobId": format!("part-{id}"), "size": 10,
        "name": format!("{id}.pdf"), "type": "application/pdf",
        "disposition": "attachment"
    }]);
    email
}

fn listed_ids(call: &Value) -> Vec<&str> {
    call["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect()
}

/// One attachment listing request with the full byte budget.
async fn list_once(ctx: &SyncCtx, config: &AccountConfig, c: &ConnectedClient) -> bool {
    let mut budget = ATTACHMENT_LISTING_BYTES;
    list_attachments(ctx, config, c, &mut budget).await.unwrap()
}

async fn attachment_rows(ctx: &SyncCtx) -> Vec<(String, String, String, String)> {
    ctx.db
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.jmap_id, a.part_id, a.filename, a.jmap_blob_id
                 FROM attachments a JOIN messages m ON m.id = a.message_id
                 ORDER BY m.jmap_id, a.part_id",
            )?;
            Ok(stmt
                .query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn header_sync_leaves_attachment_lists_to_the_listing_pass() {
    let (_dir, ctx, config) = fixture().await;
    let mock = MockJmap {
        emails: vec![
            with_attachment(email("email-a", "thread-a"), 100, "2026-10-08T12:00:00Z"),
            email("email-b", "thread-b"),
        ],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    // Stalwart reads every requested message in full to list attachments.
    let header_pages = mock.calls("Email/get");
    assert!(!header_pages.is_empty());
    for page in &header_pages {
        assert!(
            !page["properties"]
                .as_array()
                .unwrap()
                .contains(&json!("attachments")),
            "{page}"
        );
    }
    assert!(attachment_rows(&ctx).await.is_empty());

    assert!(list_once(&ctx, &config, &mock.connected).await);
    let listing = mock.calls("Email/get").pop().unwrap();
    assert_eq!(listed_ids(&listing), ["email-a"]);
    assert_eq!(
        listing["properties"],
        json!(["id", "blobId", "attachments"])
    );
    assert_eq!(
        attachment_rows(&ctx).await,
        [(
            "email-a".to_owned(),
            "2".to_owned(),
            "email-a.pdf".to_owned(),
            "part-email-a".to_owned()
        )]
    );
    let calls = mock.calls("Email/get").len();
    assert!(!list_once(&ctx, &config, &mock.connected).await);
    assert_eq!(mock.calls("Email/get").len(), calls);
    mock.task.abort();
}

#[tokio::test]
async fn attachment_listing_bounds_the_message_bytes_of_each_request() {
    let (_dir, ctx, config) = fixture().await;
    let mib = 1024 * 1024;
    let mock = MockJmap {
        emails: vec![
            with_attachment(
                email("email-a", "thread-a"),
                20 * mib,
                "2026-10-08T12:00:05Z",
            ),
            with_attachment(
                email("email-b", "thread-b"),
                20 * mib,
                "2026-10-08T12:00:04Z",
            ),
            with_attachment(
                email("email-c", "thread-c"),
                40 * mib,
                "2026-10-08T12:00:03Z",
            ),
            with_attachment(email("email-d", "thread-d"), 1024, "2026-10-08T12:00:02Z"),
            with_attachment(email("email-e", "thread-e"), 1024, "2026-10-08T12:00:01Z"),
        ],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let headers = mock.calls("Email/get").len();
    while list_once(&ctx, &config, &mock.connected).await {}
    let listings = mock.calls("Email/get").split_off(headers);
    // Newest first; a message larger than the budget goes alone.
    assert_eq!(
        listings.iter().map(listed_ids).collect::<Vec<_>>(),
        [
            vec!["email-a"],
            vec!["email-b"],
            vec!["email-c"],
            vec!["email-d", "email-e"],
        ]
    );
    assert_eq!(attachment_rows(&ctx).await.len(), 5);
    mock.task.abort();
}

#[tokio::test]
async fn attachment_listing_moves_past_messages_the_server_no_longer_matches() {
    let (_dir, ctx, config) = fixture().await;
    let mock = MockJmap {
        emails: vec![
            with_attachment(email("email-a", "thread-a"), 100, "2026-10-08T12:00:02Z"),
            with_attachment(email("email-b", "thread-b"), 100, "2026-10-08T12:00:01Z"),
        ],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    ctx.db
        .write(|conn| {
            // Header sync has not seen the server's current copy yet.
            conn.execute(
                "UPDATE messages SET jmap_blob_id='blob-newer' WHERE jmap_id='email-b'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let headers = mock.calls("Email/get").len();
    // The server has since deleted email-a.
    let gone = MockJmap {
        emails: vec![
            with_attachment(email("email-a", "thread-a"), 100, "2026-10-08T12:00:02Z"),
            with_attachment(email("email-b", "thread-b"), 100, "2026-10-08T12:00:01Z"),
        ],
        missing: vec!["email-a"],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    assert!(list_once(&ctx, &config, &gone.connected).await);
    assert!(!list_once(&ctx, &config, &gone.connected).await);
    assert_eq!(gone.calls("Email/get").len(), 1);
    assert_eq!(mock.calls("Email/get").len(), headers);
    assert!(attachment_rows(&ctx).await.is_empty());
    ctx.db
        .read(|conn| {
            let markers = conn
                .prepare("SELECT jmap_id, jmap_attachments_blob_id FROM messages ORDER BY jmap_id")?
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(
                markers,
                [
                    ("email-a".to_owned(), "blob-email-a".to_owned()),
                    ("email-b".to_owned(), "blob-newer".to_owned())
                ]
            );
            Ok(())
        })
        .await
        .unwrap();
    mock.task.abort();
    gone.task.abort();
}

#[tokio::test]
async fn adopting_a_message_drops_the_attachment_rows_of_its_previous_copy() {
    let (_dir, ctx, config) = fixture().await;
    let received = chrono::DateTime::parse_from_rfc3339("2026-10-08T12:00:00Z")
        .unwrap()
        .timestamp_millis();
    let local = ctx
        .db
        .write(move |conn| {
            let (_, message) = crate::db::testutil::seed_message(
                conn,
                "sender@mail.example",
                "Conversation",
                false,
            );
            conn.execute(
                "UPDATE messages SET message_id='email-a@mail.example', size=100,
                        date=?2, internal_date=?2, has_attachments=1
                 WHERE id=?1",
                params![message, received],
            )?;
            conn.execute(
                "INSERT INTO attachments(message_id, part_id, filename, imap_section)
                 VALUES(?1, '2', 'old-copy.pdf', '2')",
                [message],
            )?;
            Ok(message)
        })
        .await
        .unwrap();
    let mock = MockJmap {
        emails: vec![with_attachment(
            email("email-a", "thread-a"),
            100,
            "2026-10-08T12:00:00Z",
        )],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    ctx.db
        .read(move |conn| {
            let adopted = repo::messages::by_jmap_id(conn, 1, "email-a")?.unwrap();
            assert_eq!(adopted.id, local);
            let queue = repo::messages::jmap_attachment_listing_queue(conn, 1, 10, &[])?;
            assert_eq!(
                queue.iter().map(|item| item.message_id).collect::<Vec<_>>(),
                [local]
            );
            Ok(())
        })
        .await
        .unwrap();
    assert!(attachment_rows(&ctx).await.is_empty());
    assert!(list_once(&ctx, &config, &mock.connected).await);
    assert_eq!(
        attachment_rows(&ctx).await,
        [(
            "email-a".to_owned(),
            "2".to_owned(),
            "email-a.pdf".to_owned(),
            "part-email-a".to_owned()
        )]
    );
    mock.task.abort();
}

/// Email/get calls naming more than two messages answer too late.
fn slow_header_pages(method: &str, args: &Value) -> Option<Duration> {
    let ids = args["ids"].as_array()?;
    (method == "Email/get" && ids.len() > 2).then_some(Duration::from_secs(5))
}

#[tokio::test]
async fn header_pages_that_time_out_are_fetched_in_halves() {
    let (_dir, ctx, config) = fixture().await;
    let mut mock = MockJmap {
        emails: (0..6)
            .map(|n| email(&format!("email-{n}"), &format!("thread-{n}")))
            .collect(),
        max_objects_in_get: 6,
        delay: Some(slow_header_pages),
        ..MockJmap::default()
    }
    .start()
    .await;
    mock.connected.timeout = Duration::from_millis(300);
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let pages = mock
        .calls("Email/get")
        .iter()
        .map(|call| call["ids"].as_array().unwrap().len())
        .collect::<Vec<_>>();
    // After the state request, pages of six and three time out; the rest
    // keep the size that worked.
    assert_eq!(pages, [0, 6, 3, 1, 1, 1, 1, 1, 1]);
    assert_eq!(
        saved_email_state(&ctx, 1).await.unwrap(),
        Some("state-0".into())
    );
    ctx.db
        .read(|conn| {
            let count: i64 = conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            assert_eq!(count, 6);
            Ok(())
        })
        .await
        .unwrap();
    mock.task.abort();
}

/// Attachment listings answer too late when they name more than one message,
/// and always for email-a.
fn slow_listings(method: &str, args: &Value) -> Option<Duration> {
    let ids = args["ids"].as_array()?;
    let listing = args["properties"]
        .as_array()
        .is_some_and(|properties| properties.contains(&json!("attachments")));
    (method == "Email/get" && listing && (ids.len() > 1 || ids.contains(&json!("email-a"))))
        .then_some(Duration::from_secs(5))
}

/// Attachment listings answer too late when they name more than one message.
fn slow_shared_listings(method: &str, args: &Value) -> Option<Duration> {
    let ids = args["ids"].as_array()?;
    let listing = args["properties"]
        .as_array()
        .is_some_and(|properties| properties.contains(&json!("attachments")));
    (method == "Email/get" && listing && ids.len() > 1).then_some(Duration::from_secs(5))
}

#[tokio::test]
async fn attachment_listings_that_time_out_shrink_without_known_sizes() {
    let (_dir, ctx, config) = fixture().await;
    let mut mock = MockJmap {
        emails: vec![
            with_attachment(email("email-x", "thread-x"), 0, "2026-10-08T12:00:02Z"),
            with_attachment(email("email-y", "thread-y"), 0, "2026-10-08T12:00:01Z"),
        ],
        max_objects_in_get: 500,
        delay: Some(slow_shared_listings),
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    mock.connected.timeout = Duration::from_millis(300);
    let headers = mock.calls("Email/get").len();
    let mut budget = ATTACHMENT_LISTING_BYTES;
    tokio::time::timeout(Duration::from_secs(10), async {
        while list_attachments(&ctx, &config, &mock.connected, &mut budget)
            .await
            .unwrap()
        {}
    })
    .await
    .expect("listing made no progress");
    let listings = mock.calls("Email/get").split_off(headers);
    assert_eq!(
        listings.iter().map(listed_ids).collect::<Vec<_>>(),
        [vec!["email-x", "email-y"], vec!["email-x"], vec!["email-y"]]
    );
    assert_eq!(attachment_rows(&ctx).await.len(), 2);
    mock.task.abort();
}

#[tokio::test]
async fn attachment_listings_that_time_out_shrink_and_skip_what_never_answers() {
    let (_dir, ctx, config) = fixture().await;
    let mut mock = MockJmap {
        emails: vec![
            with_attachment(email("email-a", "thread-a"), 1024, "2026-10-08T12:00:03Z"),
            with_attachment(email("email-b", "thread-b"), 1024, "2026-10-08T12:00:02Z"),
            with_attachment(email("email-c", "thread-c"), 1024, "2026-10-08T12:00:01Z"),
        ],
        max_objects_in_get: 500,
        delay: Some(slow_listings),
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    mock.connected.timeout = Duration::from_millis(300);
    let headers = mock.calls("Email/get").len();
    let mut budget = ATTACHMENT_LISTING_BYTES;
    while list_attachments(&ctx, &config, &mock.connected, &mut budget)
        .await
        .unwrap()
    {}
    let listings = mock.calls("Email/get").split_off(headers);
    assert_eq!(
        listings.iter().map(listed_ids).collect::<Vec<_>>(),
        [
            vec!["email-a", "email-b", "email-c"],
            vec!["email-a"],
            vec!["email-b"],
            vec!["email-c"],
        ]
    );
    // Half of what timed out, which later listings keep.
    assert_eq!(budget, 1536);
    assert_eq!(
        attachment_rows(&ctx)
            .await
            .into_iter()
            .map(|row| row.0)
            .collect::<Vec<_>>(),
        ["email-b", "email-c"]
    );
    mock.task.abort();
}

#[tokio::test]
async fn interrupted_full_sync_resumes_where_it_stopped() {
    let (_dir, ctx, config) = fixture().await;
    let fail = Arc::new(AtomicBool::new(true));
    let mock = MockJmap {
        emails: vec![
            email("email-a", "thread-a"),
            email("email-b", "thread-b"),
            email("email-c", "thread-c"),
        ],
        fail_on: Some(("email-c", fail.clone())),
        ..MockJmap::default()
    }
    .start()
    .await;
    assert!(run_sync(&ctx, &config, &mock.connected).await.is_err());
    assert_eq!(saved_email_state(&ctx, 1).await.unwrap(), None);
    let first_attempt = mock.calls("Email/get").len();

    fail.store(false, Ordering::SeqCst);
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    // Only what is still missing is fetched, and the state the full sync
    // started from becomes the checkpoint.
    let resumed = mock.calls("Email/get").split_off(first_attempt);
    assert_eq!(
        resumed.iter().map(listed_ids).collect::<Vec<_>>(),
        [vec!["email-c"]]
    );
    assert_eq!(
        saved_email_state(&ctx, 1).await.unwrap(),
        Some("state-0".into())
    );
    assert_eq!(unfinished_full_sync(&ctx, 1).await.unwrap(), None);
    ctx.db
        .read(|conn| {
            let stored: i64 =
                conn.query_row("SELECT COUNT(*) FROM jmap_full_sync_stored", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(stored, 0);
            let messages: i64 =
                conn.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0))?;
            assert_eq!(messages, 3);
            Ok(())
        })
        .await
        .unwrap();
    mock.task.abort();
}

/// A pass that runs while the user makes the mail history longer ends with
/// the history that it started with. The next pass gets the older mail.
#[tokio::test]
async fn a_history_changed_during_a_pass_is_synced_by_the_next_one() {
    let now = chrono::Utc::now();
    for full in [true, false] {
        let (_dir, ctx, mut config) = fixture().await;
        let mock = MockJmap {
            emails: vec![
                received(email("recent", "t1"), now - chrono::Duration::days(1)),
                received(email("old", "t2"), now - chrono::Duration::days(60)),
            ],
            changes: Some(json!({"created": ["recent"], "updated": [], "destroyed": []})),
            ..MockJmap::default()
        }
        .start()
        .await;
        if !full {
            ctx.db
                .write(|conn| {
                    conn.execute(
                        "INSERT INTO jmap_sync_state (account_id, email_state)
                         VALUES (1, 'state-0')",
                        [],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
        }
        // The pass has the shorter history, and the store has the longer one
        // before the pass ends.
        config.settings.mail_history = MailHistory::OneMonth;
        if full {
            run_sync(&ctx, &config, &mock.connected).await.unwrap();
        } else {
            // The change comes after the pass read its state.
            let (ids, destroyed, state) = changes(&mock.connected, "state-0".into()).await.unwrap();
            change_history(&ctx, MailHistory::All).await;
            finish_email_sync(
                &ctx,
                &config,
                (ids.into_iter().collect(), ctx.jmap_sends.so_far()),
                destroyed,
                state,
                false,
            )
            .await
            .unwrap();
        }
        assert_eq!(saved_email_state(&ctx, 1).await.unwrap(), None, "{full}");
        let before = mock.calls("Email/get").len();

        config.settings.mail_history = MailHistory::All;
        run_sync(&ctx, &config, &mock.connected).await.unwrap();
        assert_eq!(stored_mail(&ctx).await, ["old", "recent"], "{full}");
        assert!(saved_email_state(&ctx, 1).await.unwrap().is_some());
        if full {
            // What the pass stored isn't fetched again.
            let fetched = mock.calls("Email/get").split_off(before);
            assert_eq!(
                fetched.iter().map(listed_ids).collect::<Vec<_>>(),
                [vec!["old"]]
            );
        }
        mock.task.abort();
    }
}

/// A worker whose copy of the settings is older than the store syncs with the
/// stored mail history. Its first pass then gets the older mail and stores the
/// Email state, and the next one reads only the changes.
#[tokio::test]
async fn a_worker_syncs_with_the_stored_mail_history() {
    let now = chrono::Utc::now();
    let (_dir, ctx, mut config) = fixture().await;
    let mock = MockJmap {
        emails: vec![
            received(email("recent", "t1"), now - chrono::Duration::days(1)),
            received(email("old", "t2"), now - chrono::Duration::days(60)),
        ],
        mailboxes: vec![json!({"id": "inbox-remote", "name": "Inbox", "role": "inbox"})],
        changes: Some(json!({"created": [], "updated": [], "destroyed": []})),
        max_objects_in_get: 10,
        ..MockJmap::default()
    }
    .start()
    .await;
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    config.username = "reader@mail.example".into();
    config.jmap_url = mock.connected.base_url.clone();
    // Without push, only the checks below start a pass.
    config.settings.push = false;
    let stored = config.settings.clone();
    ctx.db
        .write(move |conn| repo::accounts::set_settings(conn, 1, &stored))
        .await
        .unwrap();
    // The store has the whole history (see `fixture`).
    config.settings.mail_history = MailHistory::OneMonth;

    let (commands, rx) = mpsc::channel(4);
    let (_bodies, body_rx) = mpsc::channel(1);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let (_contacts, contacts_rx) = mpsc::channel(1);
    let workers = spawn(
        ctx.clone(),
        config,
        rx,
        body_rx,
        settings_rx,
        FolderChecks::default(),
        (contacts_rx, mpsc::channel::<()>(1).1),
    );
    for _ in 0..2 {
        let (complete, done) = oneshot::channel();
        commands
            .send(SyncCmd::SyncNow {
                complete: Some(complete),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), done)
            .await
            .expect("the worker didn't finish its pass")
            .unwrap()
            .unwrap();
        assert_eq!(stored_mail(&ctx).await, ["old", "recent"]);
        assert!(saved_email_state(&ctx, 1).await.unwrap().is_some());
    }
    assert_eq!(mock.calls("Email/changes").len(), 1);
    for worker in workers {
        worker.abort();
    }
    mock.task.abort();
}

/// A full sync that lists mail older than its history, to match what an earlier
/// server left here, doesn't record that mail as stored. If the history becomes
/// longer during the pass, the next pass still gets it.
#[tokio::test]
async fn older_mail_a_full_sync_skips_stays_wanted_after_a_history_change() {
    let (_dir, ctx, mut config) = fixture().await;
    let now = chrono::Utc::now();
    let ancient = (now - chrono::Duration::days(200)).timestamp_millis();
    ctx.db
        .write(move |conn| {
            let (_, leftover) = crate::db::testutil::seed_message(
                conn,
                "sender@mail.example",
                "Conversation",
                false,
            );
            conn.execute(
                "UPDATE messages SET message_id='ancient@mail.example', date=?2,
                   internal_date=?2
                 WHERE id=?1",
                params![leftover, ancient],
            )?;
            repo::messages::await_relink(conn, 1, None)?;
            Ok(())
        })
        .await
        .unwrap();
    let mock = MockJmap {
        emails: vec![
            received(email("recent", "t1"), now - chrono::Duration::days(1)),
            received(email("old", "t2"), now - chrono::Duration::days(60)),
        ],
        ..MockJmap::default()
    }
    .start()
    .await;
    // The pass has the shorter history, and the store has the longer one
    // before the pass ends. The leftover makes the pass list the older mail.
    config.settings.mail_history = MailHistory::OneMonth;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(stored_mail(&ctx).await, ["recent"]);
    assert_eq!(saved_email_state(&ctx, 1).await.unwrap(), None);

    config.settings.mail_history = MailHistory::All;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(stored_mail(&ctx).await, ["old", "recent"]);
    mock.task.abort();
}

fn received(email: Value, at: chrono::DateTime<chrono::Utc>) -> Value {
    let mut email = email;
    email["receivedAt"] = json!(at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    email
}

#[tokio::test]
async fn full_sync_after_a_server_change_keeps_only_mail_on_the_new_server() {
    let (_dir, ctx, mut config) = fixture().await;
    change_history(&ctx, MailHistory::OneMonth).await;
    config.settings.mail_history = MailHistory::OneMonth;
    let now = chrono::Utc::now();
    let day = chrono::Duration::days(1);
    let (recent, old, unmatched_old, ancient_local, ancient) = (
        now - day,
        now - day * 60,
        now - day * 70,
        now - day * 90,
        now - day * 200,
    );
    // What the account kept from its IMAP server, next to the folders its
    // first JMAP mailbox sync created.
    let (gone_action, draft) = ctx
        .db
        .write(move |conn| {
            conn.execute_batch(
                "UPDATE folders SET jmap_id = NULL WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role, jmap_id) VALUES
                   (2, 1, 'Inbox', 'inbox', 'inbox-remote'),
                   (3, 1, 'Archive', 'archive', NULL),
                   (4, 1, 'Drafts', 'drafts', NULL),
                   (5, 1, 'Drafts on the server', 'drafts', 'drafts-remote'),
                   (6, 1, 'Sent', 'sent', NULL),
                   (7, 1, 'Sent on the server', 'sent', 'sent-remote');",
            )?;
            let imap_copy =
                |folder: i64, uid: i64, message_id: &str, at: chrono::DateTime<chrono::Utc>| {
                    let (_, message) = crate::db::testutil::seed_message(
                        conn,
                        "sender@mail.example",
                        "Conversation",
                        false,
                    );
                    conn.execute(
                        "UPDATE messages SET folder_id=?2, uid=?3, message_id=?4, size=100,
                            date=?5, internal_date=?5
                     WHERE id=?1",
                        params![message, folder, uid, message_id, at.timestamp_millis()],
                    )
                    .map(|_| message)
                };
            imap_copy(1, 7, "email-recent@mail.example", recent)?;
            let gone = imap_copy(3, 7, "gone@mail.example", recent)?;
            imap_copy(1, 8, "email-old@mail.example", old)?;
            imap_copy(1, 9, "ancient-gone@mail.example", ancient_local)?;
            let draft = imap_copy(4, 3, "draft@mail.example", recent)?;
            conn.execute("UPDATE messages SET is_draft=1 WHERE id=?1", [draft])?;
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [draft])?;
            // Sent mail the IMAP server never had a copy of, in its folder and
            // in one this server has nothing like.
            for (folder, message_id) in [
                (6, "sent-here@mail.example"),
                (3, "filed-here@mail.example"),
            ] {
                conn.execute(
                    "INSERT INTO messages (account_id, folder_id, message_id, subject,
                       from_addr, date, internal_date, is_outgoing)
                     VALUES (1, ?1, ?2, 'Conversation', 'me@test.dev', ?3, ?3, 1)",
                    params![folder, message_id, recent.timestamp_millis()],
                )?;
            }
            let gone_action =
                repo::actions::enqueue(conn, 1, "trash", Some(gone), None, &json!({}), None)?;
            // As the account's move to this server left it.
            repo::messages::await_relink(conn, 1, None)?;
            Ok((gone_action, draft))
        })
        .await
        .unwrap();
    let mock = MockJmap {
        emails: vec![
            received(email("email-new", "thread-new"), recent),
            received(email("email-recent", "thread-recent"), recent),
            received(email("email-old", "thread-old"), old),
            received(
                email("email-unmatched-old", "thread-unmatched"),
                unmatched_old,
            ),
            received(email("email-ancient", "thread-ancient"), ancient),
        ],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();

    // The query reaches back to the oldest message left here, past the
    // account's month of history, so that message could be matched.
    let query = mock.calls("Email/query").pop().unwrap();
    let after =
        chrono::DateTime::parse_from_rfc3339(query["filter"]["after"].as_str().unwrap()).unwrap();
    assert!(after < ancient_local && after > ancient, "{after}");
    let listed = mock.calls("Email/get").pop().unwrap();
    assert_eq!(listed_ids(&listed).len(), 4);
    ctx.db
        .read(move |conn| {
            let messages = conn
                .prepare(
                    "SELECT COALESCE(jmap_id, message_id), folder_id, uid FROM messages
                     ORDER BY 1",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(
                messages,
                [
                    ("draft@mail.example".to_owned(), 5, None),
                    ("email-new".to_owned(), 2, None),
                    ("email-old".to_owned(), 2, None),
                    ("email-recent".to_owned(), 2, None),
                    ("filed-here@mail.example".to_owned(), 7, None),
                    ("sent-here@mail.example".to_owned(), 7, None),
                ]
            );
            let waiting: i64 = conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE relink_pending = 1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(waiting, 0);
            assert!(repo::messages::get_row(conn, draft)?.is_some());
            let folders = conn
                .prepare("SELECT id FROM folders ORDER BY id")?
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(folders, [2, 5, 7]);
            assert_eq!(
                repo::actions::get(conn, gone_action)?.unwrap().state,
                "cancelled"
            );
            Ok(())
        })
        .await
        .unwrap();
    mock.task.abort();
}

fn mailbox(id: &str, name: &str, role: Option<&str>) -> Value {
    json!({
        "id": id, "name": name, "parentId": null, "role": role,
        "myRights": {
            "mayReadItems": true, "mayAddItems": true, "mayRemoveItems": true,
            "maySetSeen": true, "maySetKeywords": true, "mayCreateChild": true,
            "mayRename": true, "mayDelete": true, "maySubmit": true
        }
    })
}

#[tokio::test]
async fn deleting_a_mailbox_only_destroys_its_children_and_their_mail() {
    for (during_delete, requests, deleted) in [
        (DuringDelete::Quiet, &["child", "work"][..], 2),
        (DuringDelete::Stale, &[][..], 0),
        (
            DuringDelete::Counts,
            &["child", "child", "work", "work"][..],
            2,
        ),
        (DuringDelete::Moved, &["child"][..], 0),
        (DuringDelete::Added, &["child", "work"][..], 1),
        (DuringDelete::Busy, &["child"; 4][..], 0),
    ] {
        let mut child = mailbox("child", "Receipts", None);
        child["parentId"] = json!("work");
        let mock = MockJmap {
            during_delete,
            made_mailboxes: Arc::new(std::sync::Mutex::new(vec![
                mailbox("work", "Work", None),
                child,
                mailbox("neighbor", "Work / Notes", None),
            ])),
            ..MockJmap::default()
        };
        let (dir, core, ctx, config, mock, _) = sends_tests::core_with_mail(mock).await;
        credentials::store_async(
            ctx.credentials.clone(),
            config.id,
            Slot::Password,
            "example-password".into(),
        )
        .await
        .unwrap();
        let original = dir.path().join("neighbor.eml");
        std::fs::write(&original, b"mail kept in the other folder").unwrap();
        let kept = original.clone();
        let (root, message) = ctx
            .db
            .write(move |conn| {
                // Mail has arrived since the last sync.
                conn.execute(
                    "UPDATE jmap_sync_state SET mailbox_state='older' WHERE account_id=1",
                    [],
                )?;
                if during_delete == DuringDelete::Stale {
                    // The server already has a child missing from our tree.
                    conn.execute(
                        "UPDATE folders SET parent_id=NULL WHERE jmap_id='child'",
                        [],
                    )?;
                }
                let root = repo::folders::by_jmap_id(conn, 1, "work")?.unwrap();
                let other = repo::folders::by_jmap_id(conn, 1, "neighbor")?.unwrap();
                assert!(other.parent_id.is_none());
                assert_eq!(other.path, "Work / Notes");
                let (_, id) =
                    crate::db::testutil::seed_message(conn, "sender@example.test", "Keep", false);
                conn.execute(
                    "UPDATE messages SET folder_id=?2, raw_path=?3 WHERE id=?1",
                    params![id, other.id, kept.to_str().unwrap()],
                )?;
                Ok((root.id, id))
            })
            .await
            .unwrap();
        let result = core.delete_folder(root).await;
        let calls = mock.calls("Mailbox/set");
        assert_eq!(calls.len(), requests.len());
        for (revision, (call, id)) in calls.iter().zip(requests).enumerate() {
            assert_eq!(call["destroy"], json!([id]));
            assert_eq!(call["ifInState"], format!("mailboxes-{revision}"));
        }
        if deleted == 2 {
            result.unwrap();
        } else {
            assert!(result.is_err());
        }
        ctx.db
            .read(move |conn| {
                // A delete response is not a full sync of the account.
                let state: String = conn.query_row(
                    "SELECT mailbox_state FROM jmap_sync_state WHERE account_id=1",
                    [],
                    |row| row.get(0),
                )?;
                assert_eq!(state, "older");
                assert_eq!(
                    repo::folders::by_jmap_id(conn, 1, "work")?.is_none(),
                    deleted == 2
                );
                assert_eq!(
                    repo::folders::by_jmap_id(conn, 1, "child")?.is_none(),
                    deleted >= 1
                );
                let neighbor = repo::folders::by_jmap_id(conn, 1, "neighbor")?.unwrap();
                assert!(
                    repo::folders::messages_in(conn, neighbor.id)?
                        .iter()
                        .any(|m| m.id == message)
                );
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(original).unwrap(),
            b"mail kept in the other folder"
        );
        mock.task.abort();
    }
}

/// Work with Receipts in it, which only its parent tells, as its path here is
/// one of its own, and Work / Notes beside them.
async fn work_and_receipts(
    delay: Option<fn(&str, &Value) -> Option<Duration>>,
) -> (tempfile::TempDir, crate::Core, SyncCtx, Mock) {
    let mut child = mailbox("child", "Receipts", None);
    child["parentId"] = json!("work");
    let mock = MockJmap {
        made_mailboxes: Arc::new(std::sync::Mutex::new(vec![
            mailbox("work", "Work", None),
            child,
            mailbox("neighbor", "Work / Notes", None),
        ])),
        delay,
        ..MockJmap::default()
    };
    let (dir, core, ctx, config, mock, _) = sends_tests::core_with_mail(mock).await;
    let password = "example-password".into();
    credentials::store_async(ctx.credentials.clone(), config.id, Slot::Password, password)
        .await
        .unwrap();
    ctx.db
        .write(|conn| {
            conn.execute(
                "UPDATE folders SET path = 'Receipts' WHERE jmap_id = 'child'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (dir, core, ctx, mock)
}

/// Mail moved here from the mailbox `from` to `to`, which the server hears of
/// in an hour. Returns the move.
async fn moved_later(ctx: &SyncCtx, from: &'static str, to: &'static str) -> i64 {
    ctx.db
        .write(move |conn| {
            let id = |jmap_id: &str| {
                let folder = repo::folders::by_jmap_id(conn, 1, jmap_id);
                folder.map(|folder| folder.unwrap().id)
            };
            let (from, to) = (id(from)?, id(to)?);
            let (thread, message) =
                crate::db::testutil::seed_message(conn, "sender@example.test", "Kept", false);
            conn.execute(
                "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
                [message, to],
            )?;
            let payload = json!({
                "srcFolderId": from, "srcFolderIds": [from],
                "targetFolderId": to, "targetFolderIds": [to],
            });
            let later = Some(now_ms() + 3_600_000);
            let (message, thread) = (Some(message), Some(thread));
            repo::actions::enqueue(conn, 1, "move", message, thread, &payload, later)
        })
        .await
        .unwrap()
}

async fn by_mailbox(ctx: &SyncCtx, id: &'static str) -> Option<i64> {
    let folder = ctx
        .db
        .read(move |conn| repo::folders::by_jmap_id(conn, 1, id));
    folder.await.unwrap().map(|folder| folder.id)
}

/// A mailbox stays while mail is leaving one in it, which is found by its
/// parent and not by its path. Mail that leaves a neighbor whose name only
/// begins the same doesn't matter.
#[tokio::test]
async fn a_mailbox_stays_while_mail_is_leaving_one_in_it() {
    let (_dir, core, ctx, mock) = work_and_receipts(None).await;
    let work = by_mailbox(&ctx, "work").await.unwrap();
    let moved = moved_later(&ctx, "child", "neighbor").await;
    let refused = core.delete_folder(work).await;
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    assert!(mock.calls("Mailbox/set").is_empty());
    assert!(by_mailbox(&ctx, "child").await.is_some());

    ctx.db
        .write(move |conn| repo::actions::set_state(conn, moved, "done", None))
        .await
        .unwrap();
    moved_later(&ctx, "neighbor", "child").await;
    core.delete_folder(work).await.unwrap();
    assert_eq!(mock.calls("Mailbox/set").len(), 2);
    assert_eq!(by_mailbox(&ctx, "work").await, None);
    assert_eq!(by_mailbox(&ctx, "child").await, None);
    assert!(by_mailbox(&ctx, "neighbor").await.is_some());
    mock.task.abort();
}

/// Mail on its way into a mailbox that is deleted here, with the one around it,
/// is still in its first ones on the server. It is back in those that stay.
#[tokio::test]
async fn mail_on_its_way_into_a_deleted_mailbox_is_back_in_its_first_ones() {
    let (_dir, core, ctx, mock) = work_and_receipts(None).await;
    let work = by_mailbox(&ctx, "work").await.unwrap();
    let child = by_mailbox(&ctx, "child").await.unwrap();
    let neighbor = by_mailbox(&ctx, "neighbor").await.unwrap();
    let moved = moved_later(&ctx, "neighbor", "child").await;
    let message = ctx.db.write(move |conn| {
        let payload = json!({
            "srcFolderId": neighbor, "srcFolderIds": [neighbor, work],
            "targetFolderId": child, "targetFolderIds": [child, work],
        });
        conn.execute(
            "UPDATE pending_actions SET payload = ?2 WHERE id = ?1",
            params![moved, payload.to_string()],
        )?;
        let message = repo::actions::get(conn, moved)?
            .unwrap()
            .message_id
            .unwrap();
        repo::gmail::set_message_folders(conn, message, &[child, work])?;
        Ok(message)
    });
    let message = message.await.unwrap();
    core.delete_folder(work).await.unwrap();
    assert_eq!(mock.calls("Mailbox/set").len(), 2);
    let after = ctx.db.read(move |conn| {
        let state = repo::actions::get(conn, moved)?.unwrap().state;
        Ok((repo::messages::filed_in(conn, message)?, state))
    });
    let (filed, state) = after.await.unwrap();
    assert_eq!(filed, [(neighbor, None)]);
    assert_eq!(state, "cancelled");
    mock.task.abort();
}

/// Mail that starts to leave while the mailboxes go one after the other keeps
/// those that are still there.
#[tokio::test]
async fn mail_that_leaves_during_a_deletion_keeps_the_rest() {
    let (_dir, core, ctx, mock) = work_and_receipts(Some(|method, args| {
        let first = method == "Mailbox/set" && args["destroy"] == json!(["child"]);
        first.then_some(Duration::from_secs(1))
    }))
    .await;
    let work = by_mailbox(&ctx, "work").await.unwrap();
    let leave = async {
        while mock.calls("Mailbox/set").is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        moved_later(&ctx, "work", "neighbor").await
    };
    let (refused, _) = tokio::join!(core.delete_folder(work), leave);
    assert!(
        matches!(refused, Err(CoreError::MailIsLeaving)),
        "{refused:?}"
    );
    let asked = mock.calls("Mailbox/set");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["destroy"], json!(["child"]));
    assert_eq!(by_mailbox(&ctx, "child").await, None);
    assert_eq!(by_mailbox(&ctx, "work").await, Some(work));
    mock.task.abort();
}

async fn synced_mailboxes(ctx: &SyncCtx) -> Vec<String> {
    ctx.db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT jmap_id FROM folders WHERE jmap_id IS NOT NULL ORDER BY jmap_id")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn mailboxes_past_the_get_limit_are_all_listed() {
    let (_dir, ctx, _config) = fixture().await;
    let mock = MockJmap {
        mailboxes: vec![
            mailbox("inbox-remote", "Inbox", Some("inbox")),
            mailbox("archive-remote", "Archive", Some("archive")),
            mailbox("projects-remote", "Projects", None),
            mailbox("receipts-remote", "Receipts", None),
            mailbox("travel-remote", "Travel", None),
        ],
        max_objects_in_get: 2,
        ..MockJmap::default()
    }
    .start()
    .await;
    sync_mailboxes(&ctx, 1, &mock.connected).await.unwrap();
    assert_eq!(
        synced_mailboxes(&ctx).await,
        [
            "archive-remote",
            "inbox-remote",
            "projects-remote",
            "receipts-remote",
            "travel-remote"
        ]
    );
    // The first answer filled the limit, so the rest came in pages of two.
    let pages = mock
        .calls("Mailbox/get")
        .iter()
        .map(|call| call["ids"].as_array().map(Vec::len))
        .collect::<Vec<_>>();
    assert_eq!(pages, [None, Some(2), Some(2), Some(1)]);
    mock.task.abort();
}

/// Without a mailbox the server marks as the archive, one at the top level
/// with that name is it. One the server marks takes its place, also later.
#[tokio::test]
async fn a_mailbox_named_archive_is_the_archive_until_the_server_marks_one() {
    let (_dir, ctx, _config) = fixture().await;
    let inbox = || mailbox("inbox-remote", "Inbox", Some("inbox"));
    let mut nested = mailbox("nested-remote", "Archive", None);
    nested["parentId"] = json!("inbox-remote");
    let named = |role| mailbox("named-remote", "archive", role);
    let old = |role| mailbox("old-remote", "Old mail", role);
    let everything = mailbox("all-remote", "Archives", Some("all"));
    let mut closed = named(None);
    closed["myRights"]["mayAddItems"] = json!(false);
    for (mailboxes, archive) in [
        (vec![inbox(), nested.clone(), everything], None),
        (vec![inbox(), closed], None),
        (
            vec![inbox(), nested, old(None), named(None)],
            Some("named-remote"),
        ),
        (
            vec![inbox(), old(Some("archive")), named(None)],
            Some("old-remote"),
        ),
        (vec![inbox(), old(None), named(None)], Some("named-remote")),
        (vec![inbox(), old(None)], None),
    ] {
        let mock = MockJmap {
            mailboxes,
            ..MockJmap::default()
        }
        .start()
        .await;
        sync_mailboxes(&ctx, 1, &mock.connected).await.unwrap();
        let found = ctx
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT jmap_id FROM folders WHERE role = 'archive' AND selectable = 1
                     AND jmap_id IS NOT NULL",
                )?;
                let found = statement.query_map([], |row| row.get(0))?;
                Ok(found.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .unwrap();
        assert_eq!(found, Vec::from_iter(archive.map(str::to_owned)));
        mock.task.abort();
    }
}

#[tokio::test]
async fn mailboxes_within_the_get_limit_take_one_request() {
    let (_dir, ctx, _config) = fixture().await;
    let mock = MockJmap {
        mailboxes: vec![
            mailbox("inbox-remote", "Inbox", Some("inbox")),
            mailbox("archive-remote", "Archive", Some("archive")),
        ],
        max_objects_in_get: 3,
        ..MockJmap::default()
    }
    .start()
    .await;
    sync_mailboxes(&ctx, 1, &mock.connected).await.unwrap();
    assert_eq!(
        synced_mailboxes(&ctx).await,
        ["archive-remote", "inbox-remote"]
    );
    assert_eq!(mock.calls("Mailbox/get").len(), 1);
    assert!(mock.calls("Mailbox/query").is_empty());
    mock.task.abort();
}

/// A Session is read again after a while, as a server such as Apache James
/// lists the accounts it delegates under the same state. Read lately, it
/// isn't. Changed, its connection gives way, so the pass connects again and
/// takes the change. One that can't be read leaves the connection as it is.
#[tokio::test]
async fn a_session_is_read_again_after_a_while() {
    let shared = Arc::new(std::sync::Mutex::new(serde_json::Map::new()));
    let down = Arc::new(AtomicBool::new(false));
    let mock = MockJmap {
        shared_accounts: shared.clone(),
        session_down: down.clone(),
        ..MockJmap::default()
    }
    .start()
    .await;
    let base = mock.connected.base_url.clone();
    shared.lock().unwrap().insert(
        "team-account".into(),
        json!({
            "name": "team@mail.example", "isPersonal": false, "isReadOnly": false,
            "accountCapabilities": {
                "urn:ietf:params:jmap:mail": {
                    "maxMailboxesPerEmail": null, "maxMailboxDepth": 10,
                    "maxSizeMailboxName": 255, "maxSizeAttachmentsPerEmail": 50_000_000,
                    "emailQuerySortOptions": ["receivedAt"], "mayCreateTopLevelMailbox": true
                },
                "urn:ietf:params:jmap:submission": {
                    "maxDelayedSend": 0, "submissionExtensions": {}
                }
            }
        }),
    );
    let read = std::time::Instant::now();
    let later = read + SESSION_REREAD_INTERVAL;

    // Read lately, the Session isn't read again, so the change doesn't show.
    let mut read_at = read;
    let kept = session_to_reuse(1, Some(mock.connected), &mut read_at, read).await;
    assert!(kept.is_some());
    assert_eq!(read_at, read);
    // A while on it is, and the connection gives way.
    assert!(
        session_to_reuse(1, kept, &mut read_at, later)
            .await
            .is_none()
    );
    assert_eq!(read_at, read);

    // The next connection has the account, and goes on while nothing
    // changes.
    let connected = client::connect_with(
        "reader@mail.example",
        "reader@mail.example",
        "example-password",
        &base,
        None,
    )
    .await
    .unwrap();
    assert!(connected.client.session().account("team-account").is_some());
    let kept = session_to_reuse(1, Some(connected), &mut read_at, later).await;
    assert!(kept.is_some());
    assert_eq!(read_at, later);

    // A Session that can't be read leaves the connection, and is tried again
    // after another while.
    down.store(true, Ordering::SeqCst);
    let last = later + SESSION_REREAD_INTERVAL;
    assert!(
        session_to_reuse(1, kept, &mut read_at, last)
            .await
            .is_some()
    );
    assert_eq!(read_at, last);
    mock.task.abort();
}

#[tokio::test]
async fn one_connection_carries_every_request_of_a_session() {
    let (_dir, ctx, config) = fixture().await;
    let mock = MockJmap {
        emails: (0..6)
            .map(|n| email(&format!("email-{n}"), &format!("thread-{n}")))
            .collect(),
        ..MockJmap::default()
    }
    .start()
    .await;
    // Discovery and the Session each used their own connection.
    let connected = mock.connections.load(Ordering::SeqCst);
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    // The state request, the query and six header pages.
    assert_eq!(mock.calls("Email/get").len(), 7);
    assert_eq!(mock.connections.load(Ordering::SeqCst), connected + 1);
    mock.task.abort();
}

#[tokio::test]
async fn body_fetches_reuse_one_session() {
    let (_dir, ctx, mut config) = fixture().await;
    let mock = MockJmap {
        emails: vec![email("email-a", "thread-a"), email("email-b", "thread-b")],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    config.jmap_url = mock.connected.base_url.clone();
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    let messages = ctx
        .db
        .read(|conn| {
            Ok([
                repo::messages::by_jmap_id(conn, 1, "email-a")?.unwrap().id,
                repo::messages::by_jmap_id(conn, 1, "email-b")?.unwrap().id,
            ])
        })
        .await
        .unwrap();
    let before = mock.connections.load(Ordering::SeqCst);
    let mut session = None;
    for message in messages {
        fetch_body(&ctx, &config, &mut session, message)
            .await
            .unwrap();
    }
    // Discovery, the Session and one connection for both downloads.
    assert_eq!(mock.connections.load(Ordering::SeqCst), before + 3);
    ctx.db
        .read(move |conn| {
            for message in messages {
                assert_eq!(
                    repo::messages::get_row(conn, message)?.unwrap().body_state,
                    "cached"
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    mock.task.abort();
}

/// A mailbox with the unread count the server keeps for it.
fn counted(id: &str, name: &str, role: Option<&str>, unread: u64) -> Value {
    let mut mailbox = mailbox(id, name, role);
    mailbox["unreadEmails"] = json!(unread);
    mailbox
}

/// Runs a count sync against a server whose Mailbox/changes answers
/// `changes`, with the account's mailboxes last read at `state`. Returns the
/// ids each Mailbox/get asked for and whether Mailbox/changes was asked.
async fn count_sync(
    (ctx, config): (&SyncCtx, &AccountConfig),
    state: &str,
    changes: Value,
) -> (Vec<Vec<String>>, bool) {
    let state = state.to_owned();
    ctx.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO jmap_sync_state(account_id, mailbox_state) VALUES (1, ?1)
                 ON CONFLICT(account_id) DO UPDATE SET mailbox_state = excluded.mailbox_state",
                [state],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mock = MockJmap {
        mailboxes: vec![
            counted("inbox-remote", "Inbox", Some("inbox"), 4),
            counted("lists-remote", "Lists", None, 7),
        ],
        mailbox_changes: Some(changes),
        ..MockJmap::default()
    }
    .start()
    .await;
    follow_mailbox_changes(ctx, config, &mock.connected)
        .await
        .unwrap();
    let gets = mock
        .calls("Mailbox/get")
        .iter()
        .map(|call| {
            assert_eq!(call["properties"], json!(["id", "unreadEmails"]));
            call["ids"]
                .as_array()
                .expect("counts are asked by id")
                .iter()
                .map(|id| id.as_str().unwrap().to_owned())
                .collect()
        })
        .collect();
    let asked_changes = !mock.calls("Mailbox/changes").is_empty();
    mock.task.abort();
    (gets, asked_changes)
}

async fn only_on_server(ctx: &SyncCtx) -> (Option<i64>, Option<i64>) {
    ctx.db
        .read(|conn| {
            Ok((
                repo::folders::server_only_unseen(conn, &[1])?,
                repo::folders::server_only_unseen(conn, &[2])?,
            ))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn counts_are_asked_only_for_mailboxes_that_changed() {
    let (_dir, ctx, config) = fixture().await;
    let account = (&ctx, &config);
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, jmap_id, backfill_done)
                 VALUES (2, 1, 'Lists', 'lists-remote', 1)",
                [],
            )?;
            // The Inbox keeps one of its four unread messages here.
            crate::db::testutil::seed_message(conn, "sender@mail.example", "Kept", false);
            Ok(())
        })
        .await
        .unwrap();
    let changed = |updated: Value, more: bool| json!({"created": [], "updated": updated, "hasMoreChanges": more});
    let mut events = ctx.bus.subscribe();
    let mut told = move || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, CoreEvent::ServerOnlyUnreadChanged { account_id: 1 }))
            .count()
    };

    // First the Inbox alone.
    let (gets, asked) = count_sync(account, "mailboxes-0", changed(json!([]), false)).await;
    assert_eq!(
        (gets, asked),
        (vec![vec!["inbox-remote".to_owned()]], false)
    );
    assert_eq!(only_on_server(&ctx).await, (Some(3), None));
    assert_eq!(told(), 1);
    // Nothing changed since: nothing asked.
    let (gets, asked) = count_sync(account, "mailboxes-0", changed(json!([]), false)).await;
    assert_eq!((gets.len(), asked), (0, false));
    assert_eq!(told(), 0);
    // Then what changed.
    let (gets, asked) = count_sync(
        account,
        "mailboxes-1",
        changed(json!(["lists-remote"]), false),
    )
    .await;
    assert_eq!((gets, asked), (vec![vec!["lists-remote".to_owned()]], true));
    assert_eq!(only_on_server(&ctx).await, (Some(3), Some(7)));

    // While mail read here is on its way, the counts wait.
    let action = ctx
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO pending_actions (account_id, kind, created_at) VALUES (1, 'mark_read', 0)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    let (gets, asked) = count_sync(
        account,
        "mailboxes-2",
        changed(json!(["inbox-remote"]), false),
    )
    .await;
    assert_eq!((gets.len(), asked), (0, false));
    ctx.db
        .write(move |conn| {
            conn.execute("DELETE FROM pending_actions WHERE id = ?1", [action])?;
            Ok(())
        })
        .await
        .unwrap();

    // When the server cannot tell what changed, other counts may be out of
    // date: only the Inbox's is known again.
    let (gets, asked) = count_sync(account, "mailboxes-2", changed(json!([]), true)).await;
    assert_eq!((gets, asked), (vec![vec!["inbox-remote".to_owned()]], true));
    assert_eq!(only_on_server(&ctx).await, (Some(3), None));
    let (gets, asked) = count_sync(
        account,
        "mailboxes-3",
        json!({"error": "cannotCalculateChanges"}),
    )
    .await;
    assert_eq!((gets, asked), (vec![vec!["inbox-remote".to_owned()]], true));
    assert_eq!(only_on_server(&ctx).await, (Some(3), None));
}

/// A JMAP account with Drafts, Scheduled and Sent, on a server that holds
/// submissions up to `max_delayed_send` seconds and, like Cyrus, lets only a
/// submission move mail into or out of Scheduled, and a draft to Alice that
/// is the server's Email `E1`.
async fn holding(max_delayed_send: u64) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64) {
    with_draft(MockJmap {
        max_delayed_send,
        guard_scheduled: true,
        places: draft_e1(),
        ..MockJmap::default()
    })
    .await
}

/// The server's Email `E1`, a draft in Drafts.
fn draft_e1() -> Arc<std::sync::Mutex<HashMap<String, Value>>> {
    Arc::new(std::sync::Mutex::new(HashMap::from([(
        "E1".to_owned(),
        draft_in("drafts-remote"),
    )])))
}

/// Where a draft in `mailbox` is.
fn draft_in(mailbox: &str) -> Value {
    json!({"mailboxIds": {mailbox: true}, "keywords": {"$draft": true}})
}

/// Where a message a server holds is: in Scheduled, no longer a draft.
fn waiting() -> Value {
    json!({"mailboxIds": {"scheduled-remote": true}, "keywords": {}})
}

/// A JMAP account with Drafts, Scheduled and Sent on `server`, and a draft
/// to Alice that is the server's Email `E1`.
async fn with_draft(server: MockJmap) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64) {
    let (dir, ctx, config) = fixture().await;
    let (mock, draft) = add_draft(server, &ctx, &config).await;
    (dir, ctx, config, mock, draft)
}

/// Starts the `server` of [`with_draft`] for the account, and adds the draft.
async fn add_draft(server: MockJmap, ctx: &SyncCtx, config: &AccountConfig) -> (Mock, i64) {
    let mock = MockJmap {
        mailboxes: vec![
            mailbox("inbox-remote", "Inbox", Some("inbox")),
            mailbox("drafts-remote", "Drafts", Some("drafts")),
            mailbox("scheduled-remote", "Scheduled", Some("scheduled")),
            mailbox("sent-remote", "Sent", Some("sent")),
        ],
        max_objects_in_get: 10,
        ..server
    }
    .start()
    .await;
    persist_session(ctx, config.id, &mock.connected)
        .await
        .unwrap();
    sync_mailboxes(ctx, config.id, &mock.connected)
        .await
        .unwrap();
    let draft = ctx
        .db
        .write(|conn| {
            let drafts = repo::folders::by_jmap_role(conn, 1, roles::DRAFTS)?.unwrap();
            conn.execute(
                "INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                 VALUES (40, 1, 'plans', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, to_json, bcc_json, date, is_read, is_draft,
                                       jmap_id)
                 VALUES (40, 1, ?1, 'plans@mail.example', 'Plans', 'reader@mail.example',
                         '[{\"name\":\"Alice\",\"email\":\"alice@mail.example\"}]',
                         '[{\"name\":null,\"email\":\"boss@mail.example\"}]',
                         1, 1, 1, 'E1')",
                [drafts.id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    (mock, draft)
}

async fn scheduled_on_server(ctx: &SyncCtx, draft: i64, send_at: i64) -> i64 {
    ctx.db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                1,
                "send",
                Some(draft),
                Some(40),
                &json!({
                    "draftId": draft, "scheduled": true, "sendAt": send_at,
                    "serverHold": true, "jmapPreparedEmailId": "E1"
                }),
                Some(now_ms()),
            )
        })
        .await
        .unwrap()
}

async fn action(ctx: &SyncCtx, id: i64) -> (String, Option<i64>, Value) {
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, not_before, payload FROM pending_actions WHERE id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        serde_json::from_str(&row.get::<_, String>(2)?).unwrap(),
                    ))
                },
            )?)
        })
        .await
        .unwrap()
}

async fn folder_role_of(ctx: &SyncCtx, message: i64) -> Option<String> {
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE m.id = ?1",
                [message],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// Whether message `message` is a draft here.
async fn is_draft(ctx: &SyncCtx, message: i64) -> bool {
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT is_draft FROM messages WHERE id = ?1",
                [message],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_server_that_holds_mail_keeps_a_scheduled_message_until_its_time() {
    let (_dir, ctx, config, mock, draft) = holding(30 * 86_400).await;
    // Read from the Session as the server sent it.
    assert_eq!(
        ctx.db
            .read(|conn| Ok(conn.query_row(
                "SELECT jmap_max_delayed_send FROM accounts WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0)
            )?))
            .await
            .unwrap(),
        30 * 86_400
    );
    let send_at = now_ms() + 3_600_000;
    let send = scheduled_on_server(&ctx, draft, send_at).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();

    let submitted = mock.calls("EmailSubmission/set");
    assert_eq!(submitted.len(), 1);
    let created = submitted[0]["create"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    let hold_for: i64 = created["envelope"]["mailFrom"]["parameters"]["HOLDFOR"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((3590..=3600).contains(&hold_for), "{hold_for}");
    assert_eq!(
        created["envelope"]["mailFrom"]["email"],
        "reader@mail.example"
    );
    assert_eq!(
        created["envelope"]["rcptTo"],
        json!([{"email": "alice@mail.example", "parameters": null},
               {"email": "boss@mail.example", "parameters": null}])
    );
    // It waits in Scheduled, no longer a draft there, as in Fastmail's own
    // Scheduled Send, and a draft still here.
    let moved = submitted[0]["onSuccessUpdateEmail"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()
        .clone();
    assert_eq!(
        moved,
        json!({"mailboxIds": {"scheduled-remote": true}, "keywords/$draft": null})
    );
    assert_eq!(mock.places.lock().unwrap()["E1"], waiting());
    let (state, not_before, payload) = action(&ctx, send).await;
    assert_eq!(state, "pending");
    assert_eq!(not_before, Some(repo::actions::HELD));
    assert_eq!(
        payload["jmapHeld"],
        json!({"submissionId": "S1", "emailId": "E1"})
    );
    assert_eq!(payload["sendAt"], send_at);
    assert!(payload.get("serverHold").is_none());
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SCHEDULED)
    );

    // Cancelled: the server stops it, and the cancel makes the message a
    // draft in Drafts again, as only it may.
    let moves = mock.calls("Email/set").len();
    ctx.db
        .write(move |conn| repo::actions::request_unsend(conn, send, now_ms()))
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(
        mock.submissions.lock().unwrap()[0]["undoStatus"],
        "canceled"
    );
    let cancel = mock.calls("EmailSubmission/set").pop().unwrap();
    assert_eq!(cancel["update"]["S1"], json!({"undoStatus": "canceled"}));
    assert_eq!(
        cancel["onSuccessUpdateEmail"]["S1"],
        json!({"mailboxIds": {"drafts-remote": true}, "keywords/$draft": true})
    );
    assert_eq!(mock.places.lock().unwrap()["E1"], draft_in("drafts-remote"));
    assert_eq!(mock.calls("Email/set").len(), moves);
    assert_eq!(action(&ctx, send).await.0, "cancelled");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::DRAFTS)
    );
}

/// A cancel that a start over of the mail store kept: the new store has no
/// send for it and no message by the draft's number, and the server still
/// has to hear of it.
#[tokio::test]
async fn a_cancel_kept_through_a_start_over_reaches_the_server() {
    let (_dir, ctx, config, mock, draft) = holding(30 * 86_400).await;
    let send_at = now_ms() + 3_600_000;
    let send = scheduled_on_server(&ctx, draft, send_at).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.places.lock().unwrap()["E1"], waiting());

    let account_id = config.id;
    let kept = ctx
        .db
        .write(move |conn| {
            conn.execute("DELETE FROM pending_actions WHERE id = ?1", [send])?;
            repo::actions::unsend_held_again(conn, account_id, "S1", "E1", send_at, now_ms())
        })
        .await
        .unwrap()
        .expect("the store has no send of the submission");
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();

    let cancel = mock.calls("EmailSubmission/set").pop().unwrap();
    assert_eq!(cancel["update"]["S1"], json!({"undoStatus": "canceled"}));
    assert_eq!(
        mock.submissions.lock().unwrap()[0]["undoStatus"],
        "canceled"
    );
    assert_eq!(mock.places.lock().unwrap()["E1"], draft_in("drafts-remote"));
    assert_eq!(action(&ctx, kept).await.0, "cancelled");
    // Asked for once.
    let again = ctx
        .db
        .write(move |conn| {
            repo::actions::unsend_held_again(conn, account_id, "S1", "E1", send_at, now_ms())
        })
        .await
        .unwrap();
    assert_eq!(again, None);
}

/// The worker before this one asked the server to hold the message and
/// stopped before the answer came. The server gets to that request only once
/// this worker has looked for a submission and found none.
#[tokio::test]
async fn a_message_held_since_the_check_is_not_handed_over_twice() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        guard_scheduled: true,
        places: draft_e1(),
        submitted_meanwhile: Arc::new(AtomicBool::new(true)),
        ..MockJmap::default()
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    for _ in 0..2 {
        let _ = execute_actions(&ctx, &config, &mock.connected).await;
        ctx.db
            .write(move |conn| {
                Ok(conn.execute(
                    "UPDATE pending_actions SET not_before = 0
                     WHERE id = ?1 AND state = 'pending'
                       AND json_extract(payload, '$.jmapHeld') IS NULL",
                    [send],
                )?)
            })
            .await
            .unwrap();
    }
    assert_eq!(mock.submissions.lock().unwrap().len(), 1);
    // The hold that the server has is the one this send waits for.
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "pending");
    assert_eq!(payload["jmapHeld"]["submissionId"], "S1");
}

/// The server can't tell which submissions it has at the moment. The message
/// waits for that, rather than go out with nothing to keep it from going out
/// twice.
#[tokio::test]
async fn a_message_waits_while_the_server_cannot_tell_its_submissions() {
    let down = Arc::new(AtomicBool::new(true));
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        places: draft_e1(),
        submissions_down: Arc::clone(&down),
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    let _ = execute_actions(&ctx, &config, &mock.connected).await;
    assert!(mock.calls("EmailSubmission/set").is_empty());
    assert_eq!(action(&ctx, send).await.0, "pending");

    down.store(false, Ordering::SeqCst);
    ctx.db
        .write(move |conn| {
            Ok(conn.execute(
                "UPDATE pending_actions SET not_before = 0 WHERE id = ?1",
                [send],
            )?)
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.submissions.lock().unwrap().len(), 1);
    assert_eq!(action(&ctx, send).await.0, "done");
}

#[tokio::test]
async fn a_server_that_holds_mail_for_less_time_leaves_it_to_the_device() {
    let (_dir, ctx, config, mock, draft) = holding(3_600).await;
    let send_at = now_ms() + 2 * 86_400_000;
    let send = scheduled_on_server(&ctx, draft, send_at).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(mock.calls("EmailSubmission/set").is_empty());
    let (state, not_before, payload) = action(&ctx, send).await;
    assert_eq!(state, "pending");
    assert_eq!(
        not_before,
        Some(send_at),
        "this device sends it at its time"
    );
    assert!(payload.get("serverHold").is_none());
}

#[tokio::test]
async fn a_hold_cancelled_elsewhere_leaves_its_message_where_the_server_keeps_it() {
    for guarded in [false, true] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            max_delayed_send: 30 * 86_400,
            guard_scheduled: guarded,
            places: draft_e1(),
            ..MockJmap::default()
        })
        .await;
        let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        // Another app cancelled it and moved nothing.
        mock.submissions.lock().unwrap()[0]["undoStatus"] = json!("canceled");
        super::super::held::reconcile(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert_eq!(action(&ctx, send).await.0, "cancelled");
        // Moved to Drafts, unless the server keeps it in Scheduled as Cyrus
        // does: then it shows there.
        let (place, role) = if guarded {
            (waiting(), roles::SCHEDULED)
        } else {
            (draft_in("drafts-remote"), roles::DRAFTS)
        };
        assert_eq!(mock.places.lock().unwrap()["E1"], place);
        assert_eq!(
            folder_role_of(&ctx, draft).await.as_deref(),
            Some(role),
            "guarded: {guarded}"
        );
    }
}

/// A draft the server holds on a server that guards its Scheduled mailbox
/// as Cyrus does, or not, and the send that waits for it.
async fn held_draft(guarded: bool) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64, i64) {
    let (dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        guard_scheduled: guarded,
        places: draft_e1(),
        ..MockJmap::default()
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "pending");
    (dir, ctx, config, mock, draft, send)
}

#[tokio::test]
async fn a_hold_the_server_forgot_ends_as_its_message_shows() {
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    // On a server that guards Scheduled or not, where the message is,
    // whether its time came, and how its send ended.
    let cases = [
        // Sent and filed, its submission deleted, as Cyrus does.
        (true, Some(sent), false, "done", roles::SENT),
        // Cancelled by another app, or failed, as a draft in Drafts again.
        (
            true,
            Some(draft_in("drafts-remote")),
            true,
            "cancelled",
            roles::DRAFTS,
        ),
        // Cancelled and left in Scheduled, which Cyrus lets nothing but a
        // submission take it out of: it never went out, a draft or not.
        (
            true,
            Some(draft_in("scheduled-remote")),
            true,
            "cancelled",
            roles::SCHEDULED,
        ),
        (true, Some(waiting()), true, "cancelled", roles::SCHEDULED),
        // Sent and left in Scheduled, as Stalwart does, which purged the
        // submission since, also as an older version held it, a draft.
        (false, Some(waiting()), true, "done", roles::SENT),
        (
            false,
            Some(draft_in("scheduled-remote")),
            true,
            "done",
            roles::SENT,
        ),
        // Before its time nothing sent it.
        (false, Some(waiting()), false, "cancelled", roles::DRAFTS),
        // Gone from the server: its time says.
        (true, None, true, "done", roles::SENT),
        (true, None, false, "cancelled", roles::DRAFTS),
    ];
    for (guarded, place, time_came, state, role) in cases {
        let (_dir, ctx, config, mock, draft, send) = held_draft(guarded).await;
        mock.submissions.lock().unwrap().clear();
        match place.clone() {
            Some(place) => mock.places.lock().unwrap().insert("E1".into(), place),
            None => mock.places.lock().unwrap().remove("E1"),
        };
        if time_came {
            ctx.db
                .write(move |conn| {
                    conn.execute(
                        "UPDATE pending_actions SET payload = json_set(payload, '$.sendAt', ?2)
                         WHERE id = ?1",
                        params![send, now_ms() - 60_000],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
        }
        super::super::held::reconcile(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        let case = format!("{place:?}, time came: {time_came}");
        assert_eq!(action(&ctx, send).await.0, state, "{case}");
        assert_eq!(
            folder_role_of(&ctx, draft).await.as_deref(),
            Some(role),
            "{case}"
        );
    }
}

#[tokio::test]
async fn a_hold_cancelled_to_send_now_elsewhere_stays_sent() {
    let (_dir, ctx, config, mock, draft, send) = held_draft(true).await;
    // Another device took the hold back and sent the message now.
    mock.submissions.lock().unwrap()[0]["undoStatus"] = json!("canceled");
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    mock.places
        .lock()
        .unwrap()
        .insert("E1".into(), sent.clone());
    super::super::held::reconcile(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
    // Never a draft again.
    assert_eq!(mock.places.lock().unwrap()["E1"], sent);
}

#[tokio::test]
async fn cancelling_a_send_the_server_sent_and_forgot_says_it_went_out() {
    let (_dir, ctx, config, mock, draft, send) = held_draft(true).await;
    mock.submissions.lock().unwrap().clear();
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    mock.places
        .lock()
        .unwrap()
        .insert("E1".into(), sent.clone());
    ctx.db
        .write(move |conn| repo::actions::request_unsend(conn, send, now_ms()))
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
    assert_eq!(mock.places.lock().unwrap()["E1"], sent);
}

#[tokio::test]
async fn held_mail_follows_the_server_on_every_device() {
    let (_dir, ctx, config, mock, draft) = holding(30 * 86_400).await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();

    // Another device or app holds one more, of a message in Scheduled.
    let other = ctx
        .db
        .write(|conn| {
            let scheduled = repo::folders::by_jmap_role(conn, 1, roles::SCHEDULED)?.unwrap();
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, date, is_read, is_draft, jmap_id)
                 VALUES (40, 1, ?1, 'later@mail.example', 'Later', 'reader@mail.example',
                         1, 1, 1, 'E2')",
                [scheduled.id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    let later = (chrono::Utc::now() + chrono::Duration::hours(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    mock.submissions.lock().unwrap().push(json!({
        "id": "S9", "emailId": "E2", "identityId": "identity-1",
        "undoStatus": "pending", "sendAt": later
    }));
    super::super::held::reconcile(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    let mirrored = ctx
        .db
        .read(move |conn| repo::actions::held_send_of(conn, other))
        .await
        .unwrap()
        .expect("it waits here too");
    let (state, not_before, payload) = action(&ctx, mirrored).await;
    assert_eq!(state, "pending");
    assert_eq!(not_before, Some(repo::actions::HELD));
    assert_eq!(payload["jmapHeld"]["submissionId"], "S9");
    // Once is enough.
    super::super::held::reconcile(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(
        ctx.db
            .read(|conn| Ok(repo::actions::held_submissions(conn, 1)?.len()))
            .await
            .unwrap(),
        2
    );

    // The server released the first, and another device cancelled the other.
    mock.submissions.lock().unwrap()[0]["undoStatus"] = json!("final");
    mock.submissions.lock().unwrap()[1]["undoStatus"] = json!("canceled");
    super::super::held::reconcile(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
    assert_eq!(action(&ctx, mirrored).await.0, "cancelled");
    assert_eq!(
        folder_role_of(&ctx, other).await.as_deref(),
        Some(roles::DRAFTS)
    );
}

#[tokio::test]
async fn a_cancelled_hold_does_not_stop_the_message_going_out() {
    let (_dir, ctx, config, mock, draft) = holding(30 * 86_400).await;
    mock.submissions.lock().unwrap().push(json!({
        "id": "S0", "emailId": "E1", "identityId": "identity-1",
        "undoStatus": "canceled", "sendAt": "2026-11-08T10:00:00Z"
    }));
    // Sent now: the cancelled hold never went out, so this one does.
    let send = ctx
        .db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                1,
                "send",
                Some(draft),
                Some(40),
                &json!({"draftId": draft, "jmapPreparedEmailId": "E1"}),
                Some(now_ms()),
            )
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    assert_eq!(mock.submissions.lock().unwrap()[1]["undoStatus"], "final");
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
}

#[tokio::test]
async fn a_message_the_server_sent_instead_of_holding_counts_as_sent() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        max_delayed_send: 30 * 86_400,
        ignore_holds: true,
        ..MockJmap::default()
    })
    .await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    // It went out at once: it is sent, and while it is filed nothing takes
    // it back or sends it again.
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "done");
    assert_eq!(payload["jmapSubmissionAccepted"], true);
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );

    // A later try of one, after its server deleted the submission as Cyrus
    // does, hands nothing over again.
    let (_dir, ctx, config, mock, draft) = holding(30 * 86_400).await;
    let send = scheduled_on_server(&ctx, draft, now_ms() + 3_600_000).await;
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE pending_actions
                 SET payload = json_set(payload, '$.jmapSubmissionAccepted', json('true'))
                 WHERE id = ?1",
                [send],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(mock.calls("EmailSubmission/set").is_empty());
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
}

#[tokio::test]
async fn a_message_the_server_took_is_sent_even_where_filing_it_fails() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        refuse_updates: true,
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    // The server refused to file it in Sent, in an answer that follows the
    // submission's and fits no EmailSubmission/set answer. The message went
    // out all the same: the send is done, with nothing left to retry or
    // take back.
    let filed = mock.calls("Email/set");
    assert!(filed.iter().any(|call| call["update"].get("E1").is_some()));
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "done");
    assert_eq!(payload["jmapSubmissionAccepted"], true);
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
}

/// The account's own address, as an identity that sends.
async fn reader_identity(ctx: &SyncCtx, config: &AccountConfig) {
    let mut reader = config.clone();
    reader.email = "reader@mail.example".into();
    ctx.db
        .write(move |conn| repo::sender_identities::ensure_primary(conn, &reader))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_send_the_server_filed_in_sent_is_sent() {
    // The server answers the filing it was asked for after the submission,
    // with the same call id (RFC 8621 section 7.5).
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    reader_identity(&ctx, &config).await;
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.calls("EmailSubmission/set").len(), 1);
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "done");
    assert_eq!(payload["jmapSubmissionAccepted"], true);
    assert!(payload.get("uncertain").is_none());
    let identities = ctx
        .db
        .read(|conn| repo::sender_identities::list(conn, 1))
        .await
        .unwrap();
    let reader = identities
        .iter()
        .find(|identity| identity.email == "reader@mail.example")
        .unwrap();
    assert_eq!(reader.delivery_status, SenderDeliveryStatus::Confirmed);
}

/// The upload of a large message can outlast this device's claim on a
/// shared send. It doesn't go out then, as another device may send it
/// (#1701).
#[tokio::test]
async fn issue_1701_a_send_whose_claim_ran_out_during_its_upload_stays() {
    for held in [true, false] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
        reader_identity(&ctx, &config).await;
        let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
        ctx.db
            .write(move |conn| {
                let claimed = Some(now_ms() + 600_000);
                let shared =
                    repo::synced_sends::create(conn, 1, "plans@mail.example", 1, "aa", send, 1)?;
                repo::synced_sends::set_may_send_until(conn, &shared, claimed)?;
                if !held {
                    // The claim ends once the send is under way.
                    conn.execute_batch(
                        "CREATE TEMP TRIGGER claim_ends AFTER UPDATE OF state ON pending_actions
                         WHEN NEW.state = 'inflight'
                         BEGIN UPDATE synced_sends SET may_send_until = 1; END",
                    )?;
                }
                Ok(())
            })
            .await
            .unwrap();
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        let sent = mock.calls("EmailSubmission/set").len();
        assert_eq!(sent, usize::from(held));
        let (state, ..) = action(&ctx, send).await;
        assert_eq!(state, if held { "done" } else { "pending" });
        mock.task.abort();
    }
}

/// An attachment nobody waits for anymore doesn't hold up what is opened
/// next (#1701).
#[tokio::test]
async fn issue_1701_an_attachment_nobody_waits_for_makes_way() {
    use crate::sync::body_failures::testing;
    let mut fixture = testing::refused("jmap", true).await;
    // A server that takes the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.config.jmap_url = format!("http://{}/", listener.local_addr().unwrap());
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    fixture
        .ctx
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO attachments (id, message_id, jmap_blob_id) VALUES (7, ?1, 'B7')",
                [testing::MESSAGE],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let (tx, requests) = tokio::sync::mpsc::channel(1);
    let (complete, waiting) = tokio::sync::oneshot::channel();
    tx.try_send(PriorityFetchCmd::Attachment {
        attachment_id: 7,
        complete,
    })
    .unwrap();
    drop(tx);
    let worker = tokio::spawn(body_actor(
        fixture.ctx.clone(),
        fixture.config.clone(),
        requests,
    ));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!worker.is_finished());
    drop(waiting);
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .expect("the worker waits for an attachment nobody wants")
        .unwrap();
    silent.abort();
}

/// A file that comes ahead of time ends after the account's server timeout,
/// though its data still comes. A message opened meanwhile comes then (#1701).
#[tokio::test]
async fn issue_1701_a_slow_file_ahead_of_time_makes_way() {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let paths = Paths::for_tests(dir.path());
    let core = crate::Core::start_mail_ui_with_credentials(paths, credentials)
        .await
        .unwrap();
    let ctx = core.sync_ctx();
    let mock = MockJmap {
        slow_downloads: Some(Duration::from_secs(4)),
        ..MockJmap::default()
    }
    .start()
    .await;
    let (message, file) = ctx
        .db
        .write(|conn| {
            crate::db::testutil::seed_account(conn);
            conn.execute(
                "UPDATE accounts SET mail_protocol = 'jmap', settings_json =
                   json_set(settings_json, '$.connection.serverTimeoutSecs', 1)",
                [],
            )?;
            let (_, message) =
                crate::db::testutil::seed_message(conn, "sender@mail.example", "Plans", false);
            repo::messages::set_jmap_remote(conn, message, "E1", Some("blob-E1"))?;
            conn.execute(
                "UPDATE messages SET body_state = 'none' WHERE id = ?1",
                [message],
            )?;
            conn.execute(
                "INSERT INTO attachments (message_id, filename, size, jmap_blob_id)
                 VALUES (?1, 'plans.pdf', 10, 'file')",
                [message],
            )?;
            Ok((message, conn.last_insert_rowid()))
        })
        .await
        .unwrap();
    persist_session(&ctx, 1, &mock.connected).await.unwrap();
    credentials::store_async(
        ctx.credentials.clone(),
        1,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    let config = ctx
        .db
        .read(|conn| Ok(repo::accounts::get_config(conn, 1)?.unwrap()))
        .await
        .unwrap();
    let limit = Duration::from_secs(1);
    assert_eq!(config.settings.connection.server_timeout(), limit);
    let (requests, rx) = mpsc::channel(4);
    let worker = tokio::spawn(body_actor(ctx.clone(), config, rx));
    core.handles.write().await.insert(
        1,
        crate::sync::engine::AccountHandle::for_test_bodies(1, requests.clone(), worker),
    );

    let open = async {
        while mock.downloads.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        requests.try_send(PriorityFetchCmd::Body(message)).unwrap();
    };
    let (ahead, ()) = tokio::join!(core.attachment_ahead(file, 1), open);
    let error = ahead.expect_err("the file kept its place").to_string();
    assert!(error.contains("ahead of time"), "{error}");
    let opened = async {
        while message_with(&ctx, "E1").await.body_state != "cached" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), opened)
        .await
        .expect("the message didn't open");
    assert_eq!(*mock.downloads.lock().unwrap(), ["file", "blob-E1"]);
    mock.task.abort();
}

/// A message sent leaves Drafts for Sent and is no longer a draft, on the
/// server and here after the next sync, where the server takes a keyword
/// off only with null (RFC 8620 section 5.3), as Cyrus does (#876).
#[tokio::test]
async fn a_sent_message_leaves_drafts_for_sent() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        changes: Some(json!({"created": [], "updated": ["E1"], "destroyed": []})),
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        mock.places.lock().unwrap()["E1"],
        json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}})
    );
    // The next sync reads it where the server keeps it.
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO jmap_sync_state (account_id, email_state) VALUES (1, 'state-0')
                 ON CONFLICT(account_id) DO UPDATE SET email_state = excluded.email_state",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
    assert!(!is_draft(&ctx, draft).await);
    mock.task.abort();
}

/// A message carried by the mail sent shows below its text once the sent
/// copy is next opened, read from the server (#257).
#[tokio::test]
async fn a_sent_message_carrying_another_is_read_again_from_the_server() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    reader_identity(&ctx, &config).await;
    ctx.db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO draft_attachments (draft_id, file_path, filename, mime_type)
                 VALUES (?1, 'staged/Lunch.eml', 'Lunch.eml', 'message/rfc822')",
                [draft],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, send).await.0, "done");
    let read_again = ctx
        .db
        .read(move |conn| repo::messages::body_to_read_again(conn, draft))
        .await
        .unwrap();
    assert!(read_again.is_some());
}

#[tokio::test]
async fn a_read_receipt_goes_out_once_and_the_server_removes_it() {
    let (_dir, ctx, config, mock, _) = with_draft(MockJmap::default()).await;
    reader_identity(&ctx, &config).await;
    let receipt = ctx
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                 VALUES (41, 1, 'question', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, to_json, receipt_to, date, is_read, jmap_id)
                 VALUES (41, 1, 1, 'question@mail.example', 'Question', 'alice@mail.example',
                         '[{\"name\":null,\"email\":\"reader@mail.example\"}]',
                         '[{\"name\":null,\"email\":\"alice@mail.example\"}]', 1, 1, 'M1')",
                [],
            )?;
            let message = conn.last_insert_rowid();
            repo::actions::enqueue(
                conn,
                1,
                "read_receipt",
                Some(message),
                Some(41),
                &json!({"send": true, "userAgreed": true}),
                Some(now_ms()),
            )
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    // The server destroys the receipt's Email once it is submitted, and
    // answers that after the submission (RFC 8621 section 7.5). The receipt
    // went out: nothing is left to retry or to destroy.
    let submitted = mock.calls("EmailSubmission/set");
    assert_eq!(submitted.len(), 1);
    assert_eq!(
        submitted[0]["onSuccessDestroyEmail"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(action(&ctx, receipt).await.0, "done");
    assert!(destroyed(&mock).is_empty());
}

/// The draft's message as the server keeps Email `id`: in `mailbox`, with
/// `keywords`.
fn plans(id: &str, mailbox: &str, keywords: Value) -> Value {
    let mut email = email(id, "t-plans");
    email["mailboxIds"] = json!({ mailbox: true });
    email["keywords"] = keywords;
    email["messageId"] = json!(["plans@mail.example"]);
    email
}

/// The draft's message, sent: in Sent and no longer a draft.
fn plans_sent(id: &str) -> Value {
    plans(id, "sent-remote", json!({"$seen": true}))
}

/// The draft's message, still a draft.
fn plans_draft(id: &str) -> Value {
    plans(id, "drafts-remote", json!({"$draft": true, "$seen": true}))
}

/// A send of the draft due now, with `payload` besides its draft.
async fn send_of(ctx: &SyncCtx, draft: i64, mut payload: Value) -> i64 {
    payload["draftId"] = json!(draft);
    ctx.db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                1,
                "send",
                Some(draft),
                Some(40),
                &payload,
                Some(now_ms()),
            )
        })
        .await
        .unwrap()
}

/// The Emails the server was asked to destroy.
fn destroyed(mock: &Mock) -> Vec<Value> {
    mock.calls("Email/set")
        .iter()
        .flat_map(|call| call["destroy"].as_array().cloned().unwrap_or_default())
        .collect()
}

#[tokio::test]
async fn a_send_that_checks_first_finds_the_message_another_device_sent() {
    // The draft's own Email went out, and its server deleted the
    // submission, as Cyrus does; or another Email of the message went out
    // while this draft's stayed one.
    for emails in [
        vec![plans_sent("E1")],
        vec![plans_draft("E1"), plans_sent("E7")],
    ] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails,
            ..MockJmap::default()
        })
        .await;
        let send = send_of(&ctx, draft, json!({"scheduled": true, "checkFirst": true})).await;
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert!(mock.calls("EmailSubmission/set").is_empty());
        assert!(mock.calls("upload").is_empty());
        assert!(destroyed(&mock).is_empty());
        assert_eq!(action(&ctx, send).await.0, "done");
        assert_eq!(
            folder_role_of(&ctx, draft).await.as_deref(),
            Some(roles::SENT)
        );
    }
}

#[tokio::test]
async fn a_send_that_checks_first_sends_the_servers_draft_once_nothing_went_out() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({"scheduled": true, "checkFirst": true})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    // The Email another device would have sent, as it is, and only while no
    // other submission was made since the checks.
    let submitted = mock.calls("EmailSubmission/set");
    assert_eq!(submitted.len(), 1);
    let created = submitted[0]["create"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert_eq!(created["emailId"], "E1");
    assert_eq!(submitted[0]["ifInState"], "submissions-0");
    assert!(mock.calls("upload").is_empty());
    assert!(destroyed(&mock).is_empty());
    assert_eq!(action(&ctx, send).await.0, "done");
}

#[tokio::test]
async fn a_send_that_cannot_check_ends_as_one_that_may_have_gone_out() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        no_header_search: true,
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({"scheduled": true, "checkFirst": true})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(mock.calls("EmailSubmission/set").is_empty());
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(state, "failed");
    assert_eq!(payload["uncertain"], true);
}

#[tokio::test]
async fn an_email_another_device_sent_is_never_replaced() {
    // Sent: the send finds it went out, and makes no second one.
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_sent("E1")],
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(mock.calls("EmailSubmission/set").is_empty());
    assert!(mock.calls("Email/import").is_empty());
    assert!(destroyed(&mock).is_empty());
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );

    // Saved: the draft becomes a new Email beside it.
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_sent("E1")],
        ..MockJmap::default()
    })
    .await;
    let save = ctx
        .db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                1,
                "save_draft",
                Some(draft),
                Some(40),
                &json!({"draftId": draft}),
                None,
            )
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(destroyed(&mock).is_empty());
    assert_eq!(mock.calls("Email/import").len(), 1);
    assert_eq!(action(&ctx, save).await.0, "done");
    let remote = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft)?.unwrap().jmap_id))
        .await
        .unwrap();
    assert_eq!(remote.as_deref(), Some("E-uploaded-1"));
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::DRAFTS)
    );

    // A draft another app saved without `$draft` is still one, in Drafts: a
    // save replaces it.
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans("E1", "drafts-remote", json!({"$seen": true}))],
        ..MockJmap::default()
    })
    .await;
    ctx.db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                1,
                "save_draft",
                Some(draft),
                Some(40),
                &json!({"draftId": draft}),
                None,
            )
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(destroyed(&mock), vec![json!("E1")]);
}

/// A draft that was never uploaded stays on this device, and so does its move.
#[tokio::test]
async fn a_draft_the_server_does_not_have_moves_on_this_device() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    let moved = ctx
        .db
        .write(move |conn| {
            conn.execute("UPDATE messages SET jmap_id = NULL WHERE id = ?1", [draft])?;
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [draft])?;
            repo::actions::enqueue(conn, 1, "trash", Some(draft), Some(40), &json!({}), None)
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, moved).await.0, "done");
    assert!(mock.calls("Email/set").is_empty());
}

/// Archive, spam, a folder move and the move that Undo queues also stay on
/// this device for a draft that was never uploaded.
#[tokio::test]
async fn each_move_of_a_draft_the_server_does_not_have_stays_on_this_device() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    ctx.db
        .write(move |conn| {
            conn.execute("UPDATE messages SET jmap_id = NULL WHERE id = ?1", [draft])?;
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [draft])?;
            Ok(())
        })
        .await
        .unwrap();
    for kind in ["archive", "unarchive", "spam", "not_spam", "move"] {
        let queued = ctx
            .db
            .write(move |conn| {
                let inbox = repo::folders::by_jmap_role(conn, 1, roles::INBOX)?.unwrap();
                let payload = json!({"targetFolderId": inbox.id});
                repo::actions::enqueue(conn, 1, kind, Some(draft), Some(40), &payload, None)
            })
            .await
            .unwrap();
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert_eq!(action(&ctx, queued).await.0, "done", "{kind}");
    }
    assert!(mock.calls("Email/set").is_empty());
}

#[tokio::test]
async fn a_draft_moved_before_its_first_upload_stays_moved() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            tx.execute("UPDATE messages SET jmap_id = NULL WHERE id = ?1", [draft])?;
            let save = json!({"draftId": draft});
            repo::actions::enqueue(&tx, 1, "save_draft", Some(draft), Some(40), &save, None)?;
            let inbox = repo::folders::by_jmap_role(&tx, 1, roles::INBOX)?.unwrap();
            let params = ActionParams {
                target_folder_id: Some(inbox.id),
                ..Default::default()
            };
            let only = [draft];
            crate::apply_thread_action_in(&tx, 40, Some(&only), ActionKind::Move, Some(&params))?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(mock.calls("Email/import").len(), 1);
    assert_eq!(
        mock.calls("Email/set")[0]["update"]["E-uploaded-1"],
        json!({"mailboxIds/inbox-remote": true, "mailboxIds/drafts-remote": null})
    );
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::INBOX)
    );
}

/// Cyrus keeps a message in Scheduled once no submission sends it, as an
/// older version's cancel left it there, and lets nothing destroy it: its
/// send goes out as a new Email, and a discard leaves it where the server
/// keeps it.
#[tokio::test]
async fn mail_the_server_keeps_in_scheduled_is_sent_and_discarded_around_it() {
    // A draft still, as an older version held it, or not, as another app.
    for keywords in [json!({"$draft": true}), json!({})] {
        let stuck = json!({"mailboxIds": {"scheduled-remote": true}, "keywords": keywords});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            guard_scheduled: true,
            places: Arc::new(std::sync::Mutex::new(HashMap::from([(
                "E1".to_owned(),
                stuck.clone(),
            )]))),
            ..MockJmap::default()
        })
        .await;
        reader_identity(&ctx, &config).await;
        ctx.db
            .write(move |conn| {
                let scheduled = repo::folders::by_jmap_role(conn, 1, roles::SCHEDULED)?.unwrap();
                conn.execute(
                    "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
                    params![draft, scheduled.id],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        let send = send_of(&ctx, draft, json!({})).await;
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert_eq!(action(&ctx, send).await.0, "done", "{keywords}");
        let submitted = mock.calls("EmailSubmission/set");
        assert_eq!(submitted.len(), 1, "{keywords}");
        let created = submitted[0]["create"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .clone();
        assert_ne!(created["emailId"], "E1", "{keywords}");
        assert_eq!(destroyed(&mock), vec![json!("E1")], "{keywords}");
        assert_eq!(mock.places.lock().unwrap()["E1"], stuck);

        let discard = ctx
            .db
            .write(|conn| {
                repo::actions::enqueue(
                    conn,
                    1,
                    "delete_draft",
                    None,
                    None,
                    &json!({"jmapEmailId": "E1"}),
                    Some(now_ms()),
                )
            })
            .await
            .unwrap();
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert_eq!(action(&ctx, discard).await.0, "done", "{keywords}");
        assert_eq!(mock.places.lock().unwrap()["E1"], stuck);
    }
}

#[tokio::test]
async fn taking_a_keyword_off_sends_null() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        places: draft_e1(),
        ..MockJmap::default()
    })
    .await;
    mock.places.lock().unwrap().insert(
        "E1".into(),
        json!({
            "mailboxIds": {"drafts-remote": true},
            "keywords": {"$draft": true, "$seen": true, "$flagged": true, "work": true}
        }),
    );
    for (kind, payload) in [
        ("mark_unread", json!({})),
        ("unstar", json!({})),
        ("remove_label", json!({"keyword": "work"})),
    ] {
        ctx.db
            .write(move |conn| {
                repo::actions::enqueue(
                    conn,
                    1,
                    kind,
                    Some(draft),
                    Some(40),
                    &payload,
                    Some(now_ms()),
                )
            })
            .await
            .unwrap();
    }
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    let removals = json!({
        "keywords/$flagged": null, "keywords/$seen": null, "keywords/work": null
    });
    let calls = mock.calls("Email/set");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["update"], json!({"E1": removals}));
    // A server that allows only true took each off.
    assert_eq!(
        mock.places.lock().unwrap()["E1"]["keywords"],
        json!({"$draft": true})
    );
}

/// Inbox mail: a1 unread before the request, a2 already read, a3 unread
/// but newer than it; elsewhere b1 unread.
fn marking_mock() -> MockJmap {
    let mut read = email("a2", "t2");
    read["keywords"] = json!({"$seen": true});
    let mut newer = email("a3", "t3");
    newer["receivedAt"] = json!("2026-10-09T12:00:00Z");
    let mut elsewhere = email("b1", "t4");
    elsewhere["mailboxIds"] = json!({"archive-remote": true});
    MockJmap {
        emails: vec![email("a1", "t1"), read, newer, elsewhere],
        ..MockJmap::default()
    }
}

#[tokio::test]
async fn marking_a_mailbox_read_marks_its_unread_mail_from_before_the_request() {
    let mock = marking_mock().start().await;
    let before = chrono::DateTime::parse_from_rfc3339("2026-10-09T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    mark_mailbox_read(&mock.connected, "inbox-remote", &[], before)
        .await
        .unwrap();
    let seen = mock.calls("Email/set");
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["update"], json!({"a1": {"keywords/$seen": true}}));
    // It asked again until nothing was left.
    assert_eq!(mock.calls("Email/query").len(), 2);
    mock.task.abort();
}

#[tokio::test]
async fn marking_sent_read_leaves_its_deleted_mail_unread() {
    let filed = |id, mailboxes| {
        let mut email = email(id, id);
        email["mailboxIds"] = mailboxes;
        email
    };
    let (_dir, ctx, config) = fixture().await;
    let mock = MockJmap {
        emails: vec![
            filed("sent", json!({"sent-remote": true})),
            filed("both", json!({"sent-remote": true, "trash-remote": true})),
        ],
        ..MockJmap::default()
    }
    .start()
    .await;
    for (folder, marked) in [(7, "sent"), (8, "both")] {
        ctx.db
            .write(move |conn| {
                conn.execute_batch(
                    "INSERT OR IGNORE INTO folders (id, account_id, path, role, jmap_id) VALUES
                       (7, 1, 'Sent', 'sent', 'sent-remote'),
                       (8, 1, 'Trash', 'trash', 'trash-remote');",
                )?;
                let payload = json!({"folderId": folder});
                repo::actions::enqueue(conn, 1, "mark_folder_read", None, None, &payload, None)
            })
            .await
            .unwrap();
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        let seen = mock.calls("Email/set").pop().unwrap();
        assert_eq!(seen["update"], json!({marked: {"keywords/$seen": true}}));
    }
    assert_eq!(mock.calls("Email/set").len(), 2);
    mock.task.abort();
}

#[tokio::test]
async fn a_server_that_keeps_mail_unread_stops_the_marking() {
    let mock = MockJmap {
        forget_seen: true,
        ..marking_mock()
    }
    .start()
    .await;
    let before = chrono::DateTime::parse_from_rfc3339("2026-10-09T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    let result = mark_mailbox_read(&mock.connected, "inbox-remote", &[], before).await;
    assert!(matches!(result, Err(CoreError::Jmap(_))), "{result:?}");
    assert_eq!(mock.calls("Email/set").len(), 1);
    mock.task.abort();
}

/// A server search keeps what it finds and goes on where it stopped. A page
/// brings mail not kept here, with the matches kept here that it passes.
#[tokio::test]
async fn a_server_search_keeps_what_it_finds_and_goes_on_where_it_stopped() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    use chrono::TimeZone;
    let (_dir, ctx, config) = fixture().await;
    // A rule that would mark it read: found mail isn't new mail.
    ctx.db
        .write(|conn| {
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: None,
                    name: "Sender".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::From,
                        header: String::new(),
                        op: RuleOp::Is,
                        value: "sender@mail.example".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::MarkRead],
                    stop: false,
                },
                0,
            )
        })
        .await
        .unwrap();
    let at = |day| chrono::Utc.with_ymd_and_hms(2020, 3, day, 9, 0, 0).unwrap();
    let emails = vec![
        received(email("e3", "t3"), at(3)),
        received(email("e2", "t2"), at(2)),
        received(email("e1", "t1"), at(1)),
    ];
    let mock = MockJmap {
        emails,
        max_objects_in_get: 10,
        ..MockJmap::default()
    }
    .start()
    .await;
    let mut session = Some(mock.connected);
    let tree = crate::search::parse("invoice from:sender").tree.unwrap();
    let first = search_server(&ctx, &config, &mut session, &tree, &Default::default(), 2)
        .await
        .unwrap();
    assert_eq!(first.message_ids.len(), 2);
    let next = first
        .next
        .clone()
        .expect("a page that came full may have more");
    assert_eq!(next.position, 2);

    // The server got the query newest first, and the fixture's one folder,
    // the inbox, leaves nothing to keep out.
    let calls = mock.calls.lock().unwrap().clone();
    let query = &calls
        .iter()
        .find(|(method, _)| method == "Email/query")
        .unwrap()
        .1;
    assert_eq!(
        query["filter"],
        json!({"operator": "AND", "conditions": [{"text": "invoice"}, {"from": "sender"}]})
    );
    assert_eq!(
        query["sort"],
        json!([{"property": "receivedAt", "isAscending": false}])
    );
    assert_eq!(
        (query["position"].clone(), query["limit"].clone()),
        (json!(0), json!(2))
    );

    let second = search_server(&ctx, &config, &mut session, &tree, &next, 2)
        .await
        .unwrap();
    assert_eq!(second.message_ids.len(), 1);
    assert!(
        second.next.is_none(),
        "a page short of full found all there is"
    );

    // Each found email is kept once, newest first as the server gave them.
    let kept = ctx
        .db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT jmap_id FROM messages ORDER BY date DESC")?;
            Ok(stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(kept, ["e3", "e2", "e1"]);
    let read = ctx
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE is_read = 1",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(read, 0);

    // Searched again, the first page has nothing new, so the search goes on
    // to the end of the results and brings what it passed.
    let again = search_server(&ctx, &config, &mut session, &tree, &Default::default(), 2)
        .await
        .unwrap();
    let mut found = [first.message_ids, second.message_ids].concat();
    found.sort_unstable();
    let mut found_again = again.message_ids;
    found_again.sort_unstable();
    assert_eq!(found_again, found);
    assert!(again.next.is_none());
    let positions = mock
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, _)| method == "Email/query")
        .map(|(_, query)| query["position"].clone())
        .collect::<Vec<_>>();
    assert_eq!(positions, [json!(0), json!(2), json!(0), json!(2)]);
}

/// `email` with a plain body, and an HTML one when given, as a body download
/// asks for them. Without HTML, the plain part stands for it too, as RFC 8621
/// section 4.1.4 has it.
fn with_bodies(mut email: Value, plain: &str, html: Option<&str>) -> Value {
    let text_part =
        json!({"partId": "10", "blobId": "text-blob", "size": plain.len(), "type": "text/plain"});
    email["textBody"] = json!([text_part]);
    email["bodyValues"] = json!({
        "10": {"value": plain, "isEncodingProblem": false, "isTruncated": false}
    });
    match html {
        Some(html) => {
            email["htmlBody"] = json!([
                {"partId": "11", "blobId": "html-blob", "size": html.len(), "type": "text/html"}
            ]);
            email["bodyValues"]["11"] =
                json!({"value": html, "isEncodingProblem": false, "isTruncated": false});
        }
        None => email["htmlBody"] = json!([text_part]),
    }
    email
}

/// One body download request with the full byte budget.
async fn download_once(ctx: &SyncCtx, config: &AccountConfig, c: &ConnectedClient) -> bool {
    let mut budget = BODY_DOWNLOAD_BYTES;
    download_bodies(ctx, config, c, &mut budget).await.unwrap()
}

/// What each message holds of its body: its remote id, body state, text,
/// HTML and raw file.
type StoredBody = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

async fn stored_bodies(ctx: &SyncCtx) -> Vec<StoredBody> {
    ctx.db
        .read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.jmap_id, m.body_state, b.text_body, b.html_body, m.raw_path
                 FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id
                 WHERE m.jmap_id IS NOT NULL ORDER BY m.jmap_id",
            )?;
            Ok(stmt
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

/// A message's id, body state, unsubscribe link and paperclip.
struct StoredMessage {
    id: i64,
    body_state: String,
    list_unsubscribe: Option<String>,
    has_attachments: bool,
}

async fn message_with(ctx: &SyncCtx, remote_id: &'static str) -> StoredMessage {
    ctx.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id, body_state, list_unsubscribe, has_attachments FROM messages
                 WHERE jmap_id = ?1",
                [remote_id],
                |row| {
                    Ok(StoredMessage {
                        id: row.get(0)?,
                        body_state: row.get(1)?,
                        list_unsubscribe: row.get(2)?,
                        has_attachments: row.get(3)?,
                    })
                },
            )?)
        })
        .await
        .unwrap()
}

/// An account downloads the text of its messages ahead of time, without
/// their attachments, with the header fields the whole message would give
/// (#253).
#[tokio::test]
async fn bodies_download_ahead_of_time_without_their_attachments() {
    let (_dir, ctx, config) = fixture().await;
    assert_eq!(config.settings.download, DownloadPolicy::Messages);
    let mut letter = with_bodies(
        with_attachment(email("email-a", "thread-a"), 100, "2026-10-08T12:00:01Z"),
        "Plain words",
        Some("<p>HTML words</p><script>alert(1)</script>"),
    );
    letter["header:List-Unsubscribe:all"] = json!([" <https://news.example/unsubscribe>"]);
    letter["header:List-Unsubscribe-Post:all"] = json!([" List-Unsubscribe=One-Click"]);
    letter["header:List-Post:all"] = json!([" <mailto:users@news.example>"]);
    let note = with_bodies(email("email-b", "thread-b"), "Just a note", None);
    let mock = MockJmap {
        emails: vec![letter, note],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let headers = mock.calls("Email/get").len();

    assert!(download_once(&ctx, &config, &mock.connected).await);
    let downloads = mock.calls("Email/get").split_off(headers);
    assert_eq!(downloads.len(), 1);
    let request = &downloads[0];
    assert_eq!(listed_ids(request), ["email-a", "email-b"]);
    for property in ["bodyValues", "textBody", "htmlBody", "attachments"] {
        assert!(
            request["properties"]
                .as_array()
                .unwrap()
                .contains(&json!(property)),
            "{request}"
        );
    }
    assert!(
        request["properties"]
            .as_array()
            .unwrap()
            .contains(&json!("header:Authentication-Results:all"))
    );
    assert_eq!(request["fetchTextBodyValues"], true);
    assert_eq!(request["fetchHTMLBodyValues"], true);
    assert_eq!(request["maxBodyValueBytes"], MAX_BODY_VALUE_BYTES);

    let stored = stored_bodies(&ctx).await;
    let (_, state, text, html, raw) = &stored[0];
    assert_eq!(state, "cached");
    assert_eq!(text.as_deref(), Some("Plain words"));
    let html = html.as_deref().unwrap();
    assert!(
        html.contains("HTML words") && !html.contains("script"),
        "{html}"
    );
    assert_eq!(raw, &None);
    assert_eq!(
        stored[1],
        (
            "email-b".to_owned(),
            "cached".to_owned(),
            Some("Just a note".to_owned()),
            None,
            None
        )
    );
    // The attachment is listed, and waits to be opened.
    assert_eq!(
        attachment_rows(&ctx).await,
        [(
            "email-a".to_owned(),
            "2".to_owned(),
            "email-a.pdf".to_owned(),
            "part-email-a".to_owned()
        )]
    );
    assert!(mock.downloads.lock().unwrap().is_empty());
    let letter = message_with(&ctx, "email-a").await;
    assert_eq!(
        letter.list_unsubscribe.as_deref(),
        Some("<https://news.example/unsubscribe>")
    );
    assert!(letter.has_attachments);
    let detail = ctx
        .db
        .read(move |conn| repo::messages::detail(conn, letter.id))
        .await
        .unwrap();
    assert_eq!(detail.list_post.as_deref(), Some("users@news.example"));

    let calls = mock.calls("Email/get").len();
    assert!(!download_once(&ctx, &config, &mock.connected).await);
    assert!(!list_once(&ctx, &config, &mock.connected).await);
    assert_eq!(mock.calls("Email/get").len(), calls);
    mock.task.abort();
}

/// An account set to download headers alone leaves each body on the server
/// until it's opened.
#[tokio::test]
async fn an_account_set_to_headers_only_downloads_no_bodies() {
    let (_dir, ctx, mut config) = fixture().await;
    config.settings.download = DownloadPolicy::Headers;
    let mock = MockJmap {
        emails: vec![with_bodies(email("email-a", "thread-a"), "Words", None)],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let calls = mock.calls("Email/get").len();
    assert!(!download_once(&ctx, &config, &mock.connected).await);
    assert_eq!(mock.calls("Email/get").len(), calls);
    assert_eq!(stored_bodies(&ctx).await[0].1, "none");
    mock.task.abort();
}

/// A message whose text the server cut short, a small read receipt, whose
/// report is no text, and a message carrying another, which its body shows
/// sent as an attachment or not (#455, #257), download whole, as when
/// they're opened.
#[tokio::test]
async fn messages_with_more_than_their_text_download_whole() {
    let (_dir, ctx, config) = fixture().await;
    let mut long = with_bodies(email("email-a", "thread-a"), "A long text", None);
    long["receivedAt"] = json!("2026-10-08T12:00:02Z");
    long["bodyValues"]["10"]["isTruncated"] = json!(true);
    let mut receipt = with_bodies(email("email-b", "thread-b"), "It was read", None);
    receipt["receivedAt"] = json!("2026-10-08T12:00:01Z");
    receipt["attachments"] = json!([{
        "partId": "2", "blobId": "report-b", "size": 200,
        "type": "message/disposition-notification"
    }]);
    let forward = |id: &str, disposition: &str, received_at: &str| {
        let mut forward = with_bodies(email(id, &format!("thread-{id}")), "See below", None);
        forward["receivedAt"] = json!(received_at);
        forward["attachments"] = json!([{
            "partId": "2", "blobId": format!("forwarded-{id}"), "size": 300,
            "type": "message/rfc822", "disposition": disposition
        }]);
        forward
    };
    let mock = MockJmap {
        emails: vec![
            long,
            receipt,
            forward("email-c", "inline", "2026-10-08T12:00:00Z"),
            forward("email-d", "attachment", "2026-10-08T11:59:59Z"),
        ],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    while download_once(&ctx, &config, &mock.connected).await {}
    assert_eq!(
        *mock.downloads.lock().unwrap(),
        [
            "blob-email-a",
            "blob-email-b",
            "blob-email-c",
            "blob-email-d"
        ]
    );
    for (remote_id, state, _, _, raw) in stored_bodies(&ctx).await {
        assert_eq!(state, "cached", "{remote_id}");
        assert!(raw.is_some(), "{remote_id}");
    }
    mock.task.abort();
}

/// A message the server no longer sends as it is here waits as a body that
/// failed does, while the others come.
#[tokio::test]
async fn bodies_the_server_no_longer_sends_wait() {
    let (_dir, ctx, config) = fixture().await;
    ctx.db
        .write(|conn| {
            for (remote_id, blob) in [
                ("email-a", "blob-email-a"),
                ("email-gone", "blob-email-gone"),
                ("email-c", "blob-stale"),
            ] {
                let (_, message) = crate::db::testutil::seed_message(
                    conn,
                    "sender@mail.example",
                    remote_id,
                    false,
                );
                repo::messages::set_jmap_remote(conn, message, remote_id, Some(blob))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mock = MockJmap {
        emails: vec![
            with_bodies(email("email-a", "thread-a"), "Here", None),
            with_bodies(email("email-c", "thread-c"), "Changed", None),
        ],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    assert!(download_once(&ctx, &config, &mock.connected).await);
    let states = stored_bodies(&ctx)
        .await
        .into_iter()
        .map(|(remote_id, state, ..)| (remote_id, state))
        .collect::<Vec<_>>();
    assert_eq!(
        states,
        [
            ("email-a".to_owned(), "cached".to_owned()),
            ("email-c".to_owned(), "none".to_owned()),
            ("email-gone".to_owned(), "none".to_owned()),
        ]
    );
    let calls = mock.calls("Email/get").len();
    assert!(!download_once(&ctx, &config, &mock.connected).await);
    assert_eq!(mock.calls("Email/get").len(), calls);
    mock.task.abort();
}

const INVITATION: &str = concat!(
    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Example//EN\r\nMETHOD:REQUEST\r\n",
    "BEGIN:VEVENT\r\nUID:planning@mail.example\r\nDTSTAMP:20261008T120000Z\r\n",
    "DTSTART:20261010T090000Z\r\nDTEND:20261010T100000Z\r\nSUMMARY:Planning\r\n",
    "ORGANIZER:mailto:sender@mail.example\r\nATTENDEE:mailto:reader@mail.example\r\n",
    "END:VEVENT\r\nEND:VCALENDAR\r\n",
);

/// An invitation's calendar downloads as its own blob, for the card above
/// the message.
#[tokio::test]
async fn an_invitation_downloads_its_calendar() {
    let (_dir, ctx, config) = fixture().await;
    let mut invitation = with_bodies(email("email-a", "thread-a"), "Join us", None);
    invitation["attachments"] = json!([{
        "partId": "3", "blobId": "calendar-a", "size": INVITATION.len(),
        "type": "text/calendar", "name": "invite.ics"
    }]);
    let mock = MockJmap {
        emails: vec![invitation],
        blobs: vec![("calendar-a", INVITATION)],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert!(download_once(&ctx, &config, &mock.connected).await);
    assert_eq!(*mock.downloads.lock().unwrap(), ["calendar-a"]);
    let message = message_with(&ctx, "email-a").await;
    assert_eq!(message.body_state, "cached");
    let calendar = ctx
        .calendar_db
        .read(move |conn| repo::calendar::message_calendar(conn, message.id))
        .await
        .unwrap();
    assert_eq!(calendar.as_deref(), Some(INVITATION));
    mock.task.abort();
}

/// What comes ahead of time ends after its limit, as the account's sync
/// waits for it. Opened, the same message comes for as long as its data does
/// (#1701).
#[tokio::test]
async fn issue_1701_a_slow_message_ahead_of_time_makes_way() {
    let (_dir, ctx, config) = fixture().await;
    let mut long = with_bodies(email("email-a", "thread-a"), "A long text", None);
    long["bodyValues"]["10"]["isTruncated"] = json!(true);
    let mut invitation = with_bodies(email("email-b", "thread-b"), "Join us", None);
    invitation["attachments"] = json!([{
        "partId": "3", "blobId": "calendar-b", "size": INVITATION.len(),
        "type": "text/calendar", "name": "invite.ics"
    }]);
    let mut mock = MockJmap {
        emails: vec![long, invitation],
        blobs: vec![("calendar-b", INVITATION)],
        max_objects_in_get: 500,
        // The connection waits for one.
        slow_downloads: Some(Duration::from_secs(2)),
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    mock.connected.timeout = Duration::from_secs(1);
    assert!(download_once(&ctx, &config, &mock.connected).await);
    let mut asked = mock.downloads.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, ["blob-email-a", "calendar-b"]);
    for remote_id in ["email-a", "email-b"] {
        let message = message_with(&ctx, remote_id).await;
        assert_eq!(message.body_state, "none", "{remote_id}");
    }
    // They wait, and don't come ahead of time again.
    assert!(!download_once(&ctx, &config, &mock.connected).await);

    let message_id = message_with(&ctx, "email-a").await.id;
    let mut session = Some(mock.connected);
    fetch_body(&ctx, &config, &mut session, message_id)
        .await
        .unwrap();
    let message = message_with(&ctx, "email-a").await;
    assert_eq!(message.body_state, "cached");
    mock.task.abort();
}

const TICKET: &str = concat!(
    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Tickets//EN\r\n",
    "BEGIN:VEVENT\r\nUID:ticket@tickets.example\r\nDTSTAMP:20261008T120000Z\r\n",
    "DTSTART:20261010T190000Z\r\nSUMMARY:Concert\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
);

/// A ticket attached as a file of a type that says nothing downloads for
/// the card too. Other files, and calendar files too large to read for
/// their events, download only when they're opened.
#[tokio::test]
async fn a_ticket_downloads_its_calendar_and_other_files_wait() {
    let (_dir, ctx, config) = fixture().await;
    let mut order = with_bodies(email("email-a", "thread-a"), "Your tickets", None);
    order["attachments"] = json!([
        {
            "partId": "2", "blobId": "ticket-a", "size": TICKET.len(),
            "type": "application/octet-stream", "name": "Ticket.ics"
        },
        {
            "partId": "3", "blobId": "pdf-a", "size": 10,
            "type": "application/pdf", "name": "ticket.pdf"
        },
        {
            "partId": "4", "blobId": "season-a", "size": 2 * 1024 * 1024,
            "type": "application/ics", "name": "season.ics"
        }
    ]);
    let mock = MockJmap {
        emails: vec![order],
        blobs: vec![("ticket-a", TICKET)],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert!(download_once(&ctx, &config, &mock.connected).await);
    assert_eq!(*mock.downloads.lock().unwrap(), ["ticket-a"]);
    let message = message_with(&ctx, "email-a").await;
    assert_eq!(message.body_state, "cached");
    let calendar = ctx
        .calendar_db
        .read(move |conn| repo::calendar::message_calendar(conn, message.id))
        .await
        .unwrap();
    assert_eq!(calendar.as_deref(), Some(TICKET));
    mock.task.abort();
}

#[tokio::test]
async fn body_downloads_bound_the_message_bytes_of_each_request() {
    let (_dir, ctx, config) = fixture().await;
    let mib = 1024 * 1024;
    let message = |id: &str, size: i64, received_at: &str| {
        let mut email = with_bodies(email(id, &format!("thread-{id}")), "Words", None);
        email["size"] = json!(size);
        email["receivedAt"] = json!(received_at);
        email
    };
    let mock = MockJmap {
        emails: vec![
            message("email-a", 20 * mib, "2026-10-08T12:00:05Z"),
            message("email-b", 20 * mib, "2026-10-08T12:00:04Z"),
            message("email-c", 40 * mib, "2026-10-08T12:00:03Z"),
            message("email-d", 1024, "2026-10-08T12:00:02Z"),
            message("email-e", 1024, "2026-10-08T12:00:01Z"),
        ],
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let headers = mock.calls("Email/get").len();
    while download_once(&ctx, &config, &mock.connected).await {}
    let downloads = mock.calls("Email/get").split_off(headers);
    // Newest first; a message larger than the budget goes alone.
    assert_eq!(
        downloads.iter().map(listed_ids).collect::<Vec<_>>(),
        [
            vec!["email-a"],
            vec!["email-b"],
            vec!["email-c"],
            vec!["email-d", "email-e"],
        ]
    );
    assert!(
        stored_bodies(&ctx)
            .await
            .iter()
            .all(|(_, state, ..)| state == "cached")
    );
    mock.task.abort();
}

/// An embedded image without a disposition shows in its message, as a MIME
/// part read here does, and a file stays a file with a Content-ID too. Parts
/// listed under the older rule take this one when they're listed again.
#[tokio::test]
async fn embedded_parts_without_a_disposition_show_in_their_message() {
    let (_dir, ctx, config) = fixture().await;
    let mut letter = with_attachment(email("email-a", "thread-a"), 100, "2026-10-08T12:00:00Z");
    letter["attachments"] = json!([
        {
            "partId": "2", "blobId": "logo-a", "size": 10, "type": "image/png",
            "cid": "logo@mail.example"
        },
        {
            "partId": "3", "blobId": "file-a", "size": 10, "type": "application/pdf",
            "name": "a.pdf", "disposition": "attachment", "cid": "file@mail.example"
        }
    ]);
    let mock = MockJmap {
        emails: vec![letter],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let inline = || async {
        ctx.db
            .read(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT jmap_blob_id, is_inline FROM attachments ORDER BY jmap_blob_id",
                )?;
                Ok(stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    };
    let expected = [("file-a".to_owned(), false), ("logo-a".to_owned(), true)];
    assert!(list_once(&ctx, &config, &mock.connected).await);
    assert_eq!(inline().await, expected);

    ctx.db
        .write(|conn| {
            conn.execute(
                "UPDATE attachments SET is_inline = 0 WHERE jmap_blob_id = 'logo-a'",
                [],
            )?;
            conn.execute("UPDATE messages SET jmap_attachments_blob_id = NULL", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(list_once(&ctx, &config, &mock.connected).await);
    assert_eq!(inline().await, expected);
    mock.task.abort();
}

/// On a metered connection, when the device chose so, bodies wait to be
/// opened, and they download again once the connection isn't (#253).
#[tokio::test]
async fn bodies_wait_for_an_unmetered_connection() {
    let (_dir, ctx, config) = fixture().await;
    let mock = MockJmap {
        emails: vec![with_bodies(email("email-a", "thread-a"), "Words", None)],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let metered = Arc::new(AtomicBool::new(true));
    let probe = metered.clone();
    ctx.metered
        .set_probe(Arc::new(move || probe.load(Ordering::SeqCst)));
    ctx.metered.set_pause(true);
    let calls = mock.calls("Email/get").len();
    assert!(!download_once(&ctx, &config, &mock.connected).await);
    assert_eq!(mock.calls("Email/get").len(), calls);

    metered.store(false, Ordering::SeqCst);
    assert!(download_once(&ctx, &config, &mock.connected).await);
    assert_eq!(stored_bodies(&ctx).await[0].1, "cached");
    mock.task.abort();
}

#[test]
fn flowed_text_parts_read_back_into_paragraphs() {
    let part = json!({
        "partId": "10", "blobId": "text-blob", "size": 30, "type": "text/plain",
        "header:Content-Type": " text/plain; charset=utf-8; format=flowed"
    });
    let email: Email = serde_json::from_value(json!({
        "id": "flowed",
        "textBody": [part],
        "htmlBody": [part],
        "bodyValues": {"10": {
            "value": "A paragraph that \r\ngoes on.\r\n",
            "isEncodingProblem": false, "isTruncated": false
        }}
    }))
    .unwrap();
    let BodyText {
        text: plain, html, ..
    } = body_text(&email, &HashMap::new()).unwrap();
    assert_eq!(plain.as_deref(), Some("A paragraph that goes on.\r\n"));
    assert!(html.is_none());
    // A part whose Content-Type didn't come stays as it is.
    let email: Email = serde_json::from_value(json!({
        "id": "fixed",
        "textBody": [{"partId": "10", "type": "text/plain"}],
        "bodyValues": {"10": {
            "value": "A paragraph that \r\ngoes on.\r\n",
            "isEncodingProblem": false, "isTruncated": false
        }}
    }))
    .unwrap();
    let plain = body_text(&email, &HashMap::new()).unwrap().text;
    assert_eq!(plain.as_deref(), Some("A paragraph that \r\ngoes on.\r\n"));
}

#[test]
fn html_only_mail_reads_its_text_from_its_html() {
    // Without a plain part, the HTML part is the text body too (RFC 8621
    // section 4.1.4).
    let part = json!({"partId": "11", "blobId": "html-blob", "size": 44, "type": "text/html"});
    let email: Email = serde_json::from_value(json!({
        "id": "html-only",
        "textBody": [part],
        "htmlBody": [part],
        "bodyValues": {"11": {
            "value": "<div>Your order</div><div>has shipped</div>",
            "isEncodingProblem": false, "isTruncated": false
        }}
    }))
    .unwrap();
    let BodyText {
        text: plain, html, ..
    } = body_text(&email, &HashMap::new()).unwrap();
    // Search reads all of it, not just the preview.
    assert_eq!(plain.as_deref(), Some("Your order\nhas shipped\n"));
    assert_eq!(
        html.as_deref(),
        Some("<div>Your order</div><div>has shipped</div>")
    );
}

/// Lists, folder 10, which this device leaves out of the account's sync
/// (#253).
async fn leave_out_lists(ctx: &SyncCtx, config: &mut AccountConfig) {
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, jmap_id)
                 VALUES (10, 1, 'Lists', 'lists-remote')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    config.settings.unsynced_folders.insert("Lists".into());
}

/// `email` in `mailboxes` alone.
fn in_mailboxes(mut email: Value, mailboxes: &[&str]) -> Value {
    email["mailboxIds"] = mailboxes
        .iter()
        .map(|mailbox| ((*mailbox).to_owned(), json!(true)))
        .collect::<serde_json::Map<_, _>>()
        .into();
    email
}

/// A message kept here from Lists, as JMAP mail is kept.
async fn kept_in_lists(ctx: &SyncCtx, remote_id: &'static str) {
    ctx.db
        .write(move |conn| {
            let (_, message) =
                crate::db::testutil::seed_message(conn, "sender@mail.example", "Kept", false);
            conn.execute(
                "UPDATE messages SET folder_id = 10, uid = NULL, jmap_id = ?2,
                   jmap_blob_id = 'blob-' || ?2
                 WHERE id = ?1",
                params![message, remote_id],
            )?;
            conn.execute(
                "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 10)",
                [message],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The Email ids of the mail here.
async fn stored_mail(ctx: &SyncCtx) -> Vec<String> {
    ctx.db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT jmap_id FROM messages WHERE jmap_id IS NOT NULL ORDER BY jmap_id")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn new_mail_only_in_a_left_out_folder_waits_until_it_is_opened() {
    let (_dir, ctx, mut config) = fixture().await;
    leave_out_lists(&ctx, &mut config).await;
    kept_in_lists(&ctx, "gone").await;
    // An earlier pass caught up, so this one follows Email/changes.
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO jmap_sync_state (account_id, email_state) VALUES (1, 'state-0')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mock = MockJmap {
        emails: vec![
            in_mailboxes(email("only-lists", "t1"), &["lists-remote"]),
            in_mailboxes(email("both", "t2"), &["inbox-remote", "lists-remote"]),
            email("inbox", "t3"),
        ],
        changes: Some(json!({
            "created": ["only-lists", "both", "inbox"], "updated": [], "destroyed": []
        })),
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    // Mail in the Inbox too syncs. What the server deleted from Lists without
    // a word stays until Lists is opened.
    assert_eq!(stored_mail(&ctx).await, ["both", "gone", "inbox"]);

    // Opening Lists checks it: its new mail comes, and what's gone goes.
    check_left_out(&ctx, &config, &mock.connected, &HashSet::from([10]))
        .await
        .unwrap();
    assert_eq!(stored_mail(&ctx).await, ["both", "inbox", "only-lists"]);
    let queried = mock.calls("Email/query");
    assert_eq!(
        queried.last().unwrap()["filter"],
        json!({"inMailbox": "lists-remote"})
    );
    mock.task.abort();
}

/// A folder synced again gets the mail that it missed, also from a worker
/// that starts after the change, and after a pass that failed.
#[tokio::test]
async fn a_folder_synced_again_catches_up_after_a_restart() {
    let (_dir, ctx, mut config) = fixture().await;
    leave_out_lists(&ctx, &mut config).await;
    ctx.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO jmap_sync_state (account_id, email_state) VALUES (1, 'state-0');
                 UPDATE folders SET backfill_done = 1;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let fail = Arc::new(AtomicBool::new(true));
    let mock = MockJmap {
        emails: vec![in_mailboxes(email("only-lists", "t1"), &["lists-remote"])],
        changes: Some(json!({"created": [], "updated": [], "destroyed": []})),
        fail_on: Some(("only-lists", fail.clone())),
        ..MockJmap::default()
    }
    .start()
    .await;
    // Each pass starts with no folder in memory, as a new worker does.
    let pass = async |config: &AccountConfig| {
        run_sync(&ctx, config, &mock.connected).await?;
        check_folders(&ctx, config, &mock.connected, &FolderChecks::default()).await
    };
    // Left out, the folder isn't asked for.
    pass(&config).await.unwrap();
    assert!(mock.calls("Email/query").is_empty());

    config.settings.unsynced_folders.clear();
    // Its one message is unread, and only on the server so far.
    let only_there = async || {
        ctx.db
            .read(|conn| repo::folders::server_only_unseen(conn, &[10]))
            .await
            .unwrap()
    };
    ctx.db
        .write(|conn| {
            repo::folders::reopen_backfill(conn, 10)?;
            repo::folders::set_server_unseen(conn, 10, 1)
        })
        .await
        .unwrap();
    assert_eq!(only_there().await, Some(1));
    assert!(pass(&config).await.is_err());
    assert!(stored_mail(&ctx).await.is_empty());
    fail.store(false, Ordering::SeqCst);
    pass(&config).await.unwrap();
    assert_eq!(stored_mail(&ctx).await, ["only-lists"]);
    assert_eq!(only_there().await, Some(0));

    // It caught up, so the next pass only follows the changes.
    let queries = mock.calls("Email/query").len();
    pass(&config).await.unwrap();
    assert_eq!(mock.calls("Email/query").len(), queries);
    mock.task.abort();
}

#[tokio::test]
async fn a_full_sync_leaves_left_out_folders_out_and_keeps_their_mail() {
    let (_dir, ctx, mut config) = fixture().await;
    leave_out_lists(&ctx, &mut config).await;
    kept_in_lists(&ctx, "kept").await;
    let mock = MockJmap {
        emails: vec![
            in_mailboxes(email("kept", "t0"), &["lists-remote"]),
            in_mailboxes(email("only-lists", "t1"), &["lists-remote"]),
            email("inbox", "t3"),
        ],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(stored_mail(&ctx).await, ["inbox", "kept"]);
    for query in mock.calls("Email/query") {
        assert_eq!(
            query["filter"],
            json!({"inMailboxOtherThan": ["lists-remote"]})
        );
    }
    mock.task.abort();
}

/// The server dates a draft by its upload, some time after an agent saved
/// it here. Sync takes that date, and the draft stays the agent's.
#[tokio::test]
async fn an_agents_draft_stays_its_own_after_a_sync() {
    let uploaded = json!({
        "id": "E1", "blobId": "blob-E1", "threadId": "T1",
        "mailboxIds": {"drafts-remote": true}, "keywords": {"$draft": true, "$seen": true},
        "size": 100, "receivedAt": "2026-10-08T12:00:00Z",
        "messageId": ["plans@mail.example"],
        "from": [{"name": "Reader", "email": "reader@mail.example"}],
        "to": [{"name": "Alice", "email": "alice@mail.example"}],
        "subject": "Plans", "hasAttachment": false, "attachments": [], "preview": "Plans"
    });
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![uploaded],
        ..MockJmap::default()
    })
    .await;
    ctx.db
        .write(move |conn| repo::agent_drafts::record(conn, draft, "Test agent"))
        .await
        .unwrap();
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    let (date, unchanged) = ctx
        .db
        .read(move |conn| {
            let date: i64 =
                conn.query_row("SELECT date FROM messages WHERE id = ?1", [draft], |row| {
                    row.get(0)
                })?;
            Ok((date, repo::agent_drafts::unchanged(conn, draft)?))
        })
        .await
        .unwrap();
    assert_eq!(date, 1_791_460_800_000);
    assert!(unchanged);
    mock.task.abort();
}

/// An agent's draft, `E1` on the server, and a save of the agent that waits
/// to upload, with its id.
async fn agents_draft(
    server: MockJmap,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64, i64) {
    let (dir, ctx, config, mock, draft) = with_draft(server).await;
    let save = ctx
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, 'Second')",
                [draft],
            )?;
            conn.execute(
                "UPDATE messages SET body_state = 'cached' WHERE id = ?1",
                [draft],
            )?;
            repo::agent_drafts::record(conn, draft, "Test agent")?;
            let payload = json!({ "draftId": draft });
            repo::actions::enqueue(conn, 1, "save_draft", Some(draft), Some(40), &payload, None)
        })
        .await
        .unwrap();
    (dir, ctx, config, mock, draft, save)
}

/// Whether draft `draft` is still the agent's, and the state of its body.
async fn agents(ctx: &SyncCtx, draft: i64) -> (bool, String) {
    ctx.db
        .read(move |conn| {
            let body = conn.query_row(
                "SELECT body_state FROM messages WHERE id = ?1",
                [draft],
                |row| row.get(0),
            )?;
            Ok((repo::agent_drafts::unchanged(conn, draft)?, body))
        })
        .await
        .unwrap()
}

/// The user changed an agent's draft in another app, as a new Email with its
/// Message-ID or another one, or sent it, discarded it or moved it out of
/// Drafts. The agent's save waiting here gives way, and its text goes too.
#[tokio::test]
async fn an_agents_save_gives_way_to_a_change_in_another_app() {
    let mut renamed = plans_draft("E2");
    renamed["messageId"] = json!(["plans-2@mail.example"]);
    let moved = plans("E1", "inbox-remote", json!({"$draft": true}));
    for (emails, stays) in [
        (vec![plans_draft("E2")], true),
        (vec![renamed], false),
        (vec![plans_sent("E1")], true),
        (vec![], false),
        (vec![moved], true),
    ] {
        let (_dir, ctx, config, mock, draft, save) = agents_draft(MockJmap {
            emails,
            ..MockJmap::default()
        })
        .await;
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert!(mock.calls("upload").is_empty());
        assert!(mock.calls("Email/import").is_empty());
        assert!(destroyed(&mock).is_empty());
        assert_eq!(action(&ctx, save).await.0, "done");
        if stays {
            assert_eq!(agents(&ctx, draft).await, (false, "none".into()));
        } else {
            assert!(shown_as(&ctx).await.is_empty());
        }
        mock.task.abort();
    }
}

/// The messages here: the Email and the subject of each, the folder it is in
/// and whether it is a draft.
async fn shown_as(ctx: &SyncCtx) -> Vec<(Option<String>, String, String, bool)> {
    let shown = ctx.db.read(|conn| {
        let mut messages = conn.prepare(
            "SELECT m.jmap_id, m.subject, f.role, m.is_draft
             FROM messages m JOIN folders f ON f.id = m.folder_id ORDER BY m.id",
        )?;
        let messages = messages.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        Ok(messages.collect::<rusqlite::Result<Vec<_>>>()?)
    });
    shown.await.unwrap()
}

/// A sync reads what the user did to an agent's draft in another app while the
/// agent's next save waits, and leaves the draft as it is for that. Once the
/// save gives way, the draft is as the server has it (#1127).
#[tokio::test]
async fn an_agents_draft_ends_up_as_the_user_left_it_in_another_app() {
    let edited = |id: &str, message_id: &str| {
        let mut email = plans_draft(id);
        email["subject"] = json!("Changed plans");
        email["messageId"] = json!([message_id]);
        email
    };
    let moved = plans("E1", "inbox-remote", json!({"$draft": true}));
    let as_it_was = moved["subject"].as_str().unwrap().to_owned();
    let replaced = json!({"created": ["E2"], "updated": [], "destroyed": ["E1"]});
    let updated = json!({"created": [], "updated": ["E1"], "destroyed": []});
    let gone = json!({"created": [], "updated": [], "destroyed": ["E1"]});
    let changed = || Some(("E2", "Changed plans", roles::DRAFTS, true));
    for (emails, changes, left) in [
        (
            vec![edited("E2", "plans@mail.example")],
            &replaced,
            changed(),
        ),
        (
            vec![edited("E2", "plans-2@mail.example")],
            &replaced,
            changed(),
        ),
        (
            vec![moved],
            &updated,
            Some(("E1", as_it_was.as_str(), roles::INBOX, true)),
        ),
        (
            vec![plans_sent("E1")],
            &updated,
            Some(("E1", as_it_was.as_str(), roles::SENT, false)),
        ),
        (vec![], &gone, None),
    ] {
        let (_dir, ctx, config, mock, _, save) = agents_draft(MockJmap {
            emails,
            changes: Some(changes.clone()),
            ..MockJmap::default()
        })
        .await;
        let stands = ctx.db.write(|conn| {
            let sql = "UPDATE jmap_sync_state SET email_state = 'state-0'";
            Ok(conn.execute(sql, [])?)
        });
        stands.await.unwrap();
        run_sync(&ctx, &config, &mock.connected).await.unwrap();
        execute_actions(&ctx, &config, &mock.connected)
            .await
            .unwrap();
        assert_eq!(action(&ctx, save).await.0, "done", "{left:?}");
        assert!(mock.calls("Email/import").is_empty(), "{left:?}");
        let left = left.map(|(id, subject, role, draft)| {
            (
                Some(id.to_owned()),
                subject.to_owned(),
                role.to_owned(),
                draft,
            )
        });
        assert_eq!(shown_as(&ctx).await, Vec::from_iter(left));
        mock.task.abort();
    }
}

/// The server can't show the user's version. The agent's save waits for its
/// next try, and nothing changes here.
#[tokio::test]
async fn an_agents_save_waits_until_the_users_version_is_read() {
    let down = Arc::new(AtomicBool::new(true));
    let (_dir, ctx, config, mock, draft, save) = agents_draft(MockJmap {
        emails: vec![plans_draft("E2")],
        fail_on: Some(("E2", Arc::clone(&down))),
        ..MockJmap::default()
    })
    .await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, save).await.0, "pending");
    assert_eq!(agents(&ctx, draft).await, (true, "cached".into()));
    down.store(false, Ordering::SeqCst);
    let due = ctx.db.write(|conn| {
        let sql = "UPDATE pending_actions SET not_before = 0 WHERE state = 'pending'";
        Ok(conn.execute(sql, [])?)
    });
    due.await.unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(agents(&ctx, draft).await, (false, "none".into()));
    mock.task.abort();
}

/// While its Email is still in Drafts, an agent's save replaces it, and the
/// draft stays the agent's.
#[tokio::test]
async fn an_agents_save_replaces_its_draft_while_it_is_there() {
    let (_dir, ctx, config, mock, draft, save) = agents_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        ..MockJmap::default()
    })
    .await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert_eq!(destroyed(&mock), vec![json!("E1")]);
    assert_eq!(mock.calls("Email/import").len(), 1);
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(agents(&ctx, draft).await, (true, "cached".into()));
    mock.task.abort();
}

/// The user sends or discards an agent's draft in another app just as the
/// agent's save goes out. It stays sent or discarded.
#[tokio::test]
async fn an_agents_save_leaves_a_draft_gone_meanwhile_gone() {
    let (_dir, ctx, config, mock, draft, save) = agents_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        gone: vec!["E1"],
        ..MockJmap::default()
    })
    .await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    // The version that the save added goes again.
    assert_eq!(destroyed(&mock), [json!("E1"), json!("E-uploaded-1")]);
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(agents(&ctx, draft).await, (false, "none".into()));
    let linked = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft)?.unwrap().jmap_id));
    assert_eq!(linked.await.unwrap().as_deref(), Some("E1"));
    mock.task.abort();
}

fn address_book(id: &str, name: &str, subscribed: bool) -> Value {
    json!({
        "id": id, "name": name, "sortOrder": 0, "isDefault": id == "personal",
        "isSubscribed": subscribed,
        "myRights": {"mayRead": true, "mayWrite": true, "mayShare": false, "mayDelete": true}
    })
}

fn contact_card(id: &str, name: &str, email: &str, books: &[&str]) -> Value {
    let mut card = json!({
        "@type": "Card", "version": "1.0", "id": id, "uid": format!("urn:uuid:{id}"),
        "addressBookIds": books
            .iter()
            .map(|book| ((*book).to_owned(), json!(true)))
            .collect::<serde_json::Map<_, _>>(),
        "emails": {"e1": {"address": email}}
    });
    if !name.is_empty() {
        card["name"] = json!({"full": name});
    }
    card
}

fn contacts_server(
    books: Vec<Value>,
    cards: Vec<Value>,
) -> (MockJmap, Arc<std::sync::Mutex<MockContacts>>) {
    let mut contacts = MockContacts::default();
    for book in books {
        contacts.put_book(book);
    }
    for card in cards {
        contacts.put_card(card);
    }
    let contacts = Arc::new(std::sync::Mutex::new(contacts));
    let mock = MockJmap {
        contacts: Some(contacts.clone()),
        max_objects_in_get: 500,
        ..MockJmap::default()
    };
    (mock, contacts)
}

/// The saved contacts by name, with each one's address, where it is kept
/// and whether it is read-only.
async fn saved_contacts(ctx: &SyncCtx) -> Vec<(String, String, Option<String>, bool)> {
    ctx.db
        .read(|conn| {
            let ids = conn
                .prepare("SELECT id FROM contact_entries ORDER BY name, id")?
                .query_map([], |row| row.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut saved = Vec::new();
            for id in ids {
                let record = repo::contacts::get_record(conn, id)?.unwrap();
                saved.push((
                    record.name,
                    record.email,
                    record.details.source,
                    record.details.read_only,
                ));
            }
            Ok(saved)
        })
        .await
        .unwrap()
}

fn saved(name: &str, email: &str, books: &str) -> (String, String, Option<String>, bool) {
    (
        name.into(),
        email.into(),
        Some(format!("{books} · me@test.dev")),
        false,
    )
}

#[tokio::test]
async fn contacts_too_large_to_send_come_in_smaller_parts() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut mock, server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        (1..=5)
            .map(|n| {
                let id = format!("c{n}");
                contact_card(&id, &id, &format!("{id}@example.test"), &["personal"])
            })
            .collect(),
    );
    mock.max_objects_in_get = 8;
    server.lock().unwrap().most_cards_in_get = Some(2);
    let mock = mock.start().await;
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(saved_contacts(&ctx).await.len(), 5);
    assert_eq!(
        query_pages(&mock, "ContactCard/query"),
        [(0, 8), (0, 4), (0, 2), (2, 2), (4, 2)]
    );
    // Changes too: three new cards at once are too many to get.
    {
        let mut server = server.lock().unwrap();
        for n in 6..=8 {
            let id = format!("c{n}");
            server.put_card(contact_card(
                &id,
                &id,
                &format!("{id}@example.test"),
                &["personal"],
            ));
        }
    }
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(saved_contacts(&ctx).await.len(), 8);
    assert_eq!(most_changes(&mock, "ContactCard/changes"), [8, 4, 2, 2]);
    assert_eq!(mock.calls("ContactCard/query").len(), 5);
    mock.task.abort();
}

#[tokio::test]
async fn contacts_are_listed_then_follow_their_changes() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![
            address_book("personal", "Personal", true),
            address_book("team", "Team", false),
        ],
        vec![
            contact_card("ada", "Ada Lovelace", "ada@example.test", &["personal"]),
            contact_card("bob", "Bob", "bob@example.test", &["team"]),
            contact_card("cyd", "", "cyd@example.test", &["personal", "team"]),
        ],
    );
    let mock = mock.start().await;
    let mut events = ctx.bus.subscribe();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    // Bob is only in an address book the user didn't subscribe to, and a
    // card without a name shows its address.
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada Lovelace", "ada@example.test", "Personal"),
            saved("cyd@example.test", "cyd@example.test", "Personal, Team"),
        ]
    );
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::ContactsUpdated { account_id: 1 })
    ));
    // With nothing changed, one request tells so, and nothing reloads.
    let requests = mock.calls("request").len();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(mock.calls("request").len(), requests + 1);
    assert!(events.try_recv().is_err());
    // Changed on the server, each change comes on its own.
    {
        let mut server = server.lock().unwrap();
        server.put_card(contact_card(
            "ada",
            "Ada Lovelace",
            "ada@new.example",
            &["personal"],
        ));
        server.destroy_card("cyd");
        server.put_card(contact_card(
            "dee",
            "Dee",
            "dee@example.test",
            &["personal"],
        ));
    }
    let requests = mock.calls("request").len();
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada Lovelace", "ada@new.example", "Personal"),
            saved("Dee", "dee@example.test", "Personal"),
        ]
    );
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::ContactsUpdated { account_id: 1 })
    ));
    // The changes of address books and cards come in one request.
    assert_eq!(mock.calls("request").len(), requests + 1);
    assert_eq!(mock.calls("ContactCard/query").len(), 1);
    assert_eq!(mock.calls("ContactCard/changes").len(), 2);
    // A server that can't tell its changes any more lists its cards again,
    // and what it lost without a trace goes.
    {
        let mut server = server.lock().unwrap();
        server.cards.retain(|card| card["id"] != "ada");
        server.card_log.push(("ada".to_owned(), Change::Destroyed));
        server.forgotten = server.card_log.len();
    }
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Dee", "dee@example.test", "Personal")]
    );
    assert_eq!(mock.calls("ContactCard/query").len(), 2);
    // Subscribing shows the cards of an address book, and unsubscribing
    // hides them.
    server
        .lock()
        .unwrap()
        .put_book(address_book("team", "Team", true));
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Bob", "bob@example.test", "Team"),
            saved("Dee", "dee@example.test", "Personal"),
        ]
    );
    server
        .lock()
        .unwrap()
        .put_book(address_book("personal", "Personal", false));
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Bob", "bob@example.test", "Team")]
    );
    // Address books were listed once, and then came by their changes.
    let listings = mock
        .calls("AddressBook/get")
        .iter()
        .filter(|get| get.get("#ids").is_none())
        .count();
    assert_eq!(listings, 1);
    assert_eq!(mock.calls("AddressBook/changes").len(), 5);
}

async fn contact_account(ctx: &SyncCtx) -> repo::jmap_contacts::ContactAccount {
    ctx.db
        .read(|conn| repo::jmap_contacts::account(conn, 1))
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn contacts_list_again_after_failing_to_list_resubscribed_book() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![
            address_book("personal", "Personal", true),
            address_book("team", "Team", false),
        ],
        vec![
            contact_card("ada", "Ada Lovelace", "ada@example.test", &["personal"]),
            contact_card("bob", "Bob", "bob@example.test", &["team"]),
        ],
    );
    let mock = mock.start().await;
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Ada Lovelace", "ada@example.test", "Personal")]
    );
    let initial = contact_account(&ctx).await;
    assert!(initial.card_state.is_some());

    // The subscription and the need to list cards again survive a failed query.
    {
        let mut server = server.lock().unwrap();
        server.put_book(address_book("team", "Team", true));
        server.fail_query_at = Some(0);
    }
    assert!(!super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    let after_failure = contact_account(&ctx).await;
    assert!(after_failure.book_state.is_some());
    assert_ne!(after_failure.book_state, initial.book_state);
    assert_eq!(after_failure.card_state, None);

    // The next sync lists every card again and finds Bob even without any
    // card change on the server.
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(contact_account(&ctx).await.card_state, initial.card_state);
    assert_eq!(mock.calls("ContactCard/query").len(), 3);
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada Lovelace", "ada@example.test", "Personal"),
            saved("Bob", "bob@example.test", "Team"),
        ]
    );
}

#[tokio::test]
async fn contacts_retry_a_partial_listing_of_a_resubscribed_book_after_restart() {
    let (dir, ctx, _) = fixture().await;
    let (mut mock, server) = contacts_server(
        vec![address_book("team", "Team", false)],
        vec![
            contact_card("ada", "Ada", "ada@example.test", &["team"]),
            contact_card("bob", "Bob", "bob@example.test", &["team"]),
        ],
    );
    mock.max_objects_in_get = 1;
    let mock = mock.start().await;
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert!(saved_contacts(&ctx).await.is_empty());
    assert!(contact_account(&ctx).await.card_state.is_some());

    // The first page saves Ada before the second fails to fetch Bob.
    {
        let mut server = server.lock().unwrap();
        server.put_book(address_book("team", "Team", true));
        server.fail_query_at = Some(1);
    }
    assert!(!super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Ada", "ada@example.test", "Team")]
    );
    drop(ctx);

    // Reopening the store must start the listing over without duplicating Ada.
    let ctx = open_context(dir.path());
    assert_eq!(contact_account(&ctx).await.card_state, None);
    let before = mock.calls("ContactCard/query").len();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    let queries = mock.calls("ContactCard/query");
    let positions = queries[before..]
        .iter()
        .map(|query| query["position"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(positions, [0, 1]);
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada", "ada@example.test", "Team"),
            saved("Bob", "bob@example.test", "Team"),
        ]
    );

    // The completed listing lets the next sync follow changes again.
    let changes = mock.calls("ContactCard/changes").len();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(mock.calls("ContactCard/changes").len(), changes + 1);
    assert_eq!(mock.calls("ContactCard/query").len(), queries.len());
}

#[tokio::test]
async fn contacts_come_in_pages_the_server_allows() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        ["ada", "bob", "cyd"]
            .map(|id| contact_card(id, id, &format!("{id}@example.test"), &["personal"]))
            .into(),
    );
    // One object in each get.
    let mock = MockJmap {
        max_objects_in_get: 1,
        ..mock
    }
    .start()
    .await;
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(saved_contacts(&ctx).await.len(), 3);
    assert_eq!(mock.calls("ContactCard/query").len(), 3);
    {
        let mut server = server.lock().unwrap();
        server.put_card(contact_card("ada", "ada", "ada@new.example", &["personal"]));
        server.destroy_card("bob");
        server.put_card(contact_card(
            "dee",
            "dee",
            "dee@example.test",
            &["personal"],
        ));
    }
    let requests = mock.calls("request").len();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    // The first change comes with those of the address books, and each
    // other one in a request of its own.
    assert_eq!(mock.calls("request").len(), requests + 3);
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("ada", "ada@new.example", "Personal"),
            saved("cyd", "cyd@example.test", "Personal"),
            saved("dee", "dee@example.test", "Personal"),
        ]
    );
    // Caught up, the next sync takes one request again.
    let requests = mock.calls("request").len();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(mock.calls("request").len(), requests + 1);
}

#[tokio::test]
async fn carddav_keeps_syncing_an_accounts_contacts() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, _server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![contact_card(
            "ada",
            "Ada",
            "ada@example.test",
            &["personal"],
        )],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(saved_contacts(&ctx).await.len(), 1);
    // The same cards would show twice.
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO carddav_config (account_id, base_url, username, home_set_url)
                 VALUES (1, 'https://dav.example', 'me', 'https://dav.example/home/')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert!(saved_contacts(&ctx).await.is_empty());
    assert_eq!(mock.calls("ContactCard/query").len(), 1);
    // Its settings still show that the server offers them.
    assert_eq!(offered_contacts(&ctx).await, [1]);
}

/// The accounts whose servers offer contacts.
async fn offered_contacts(ctx: &SyncCtx) -> Vec<i64> {
    ctx.db
        .read(|conn| repo::jmap_contacts::offered(conn))
        .await
        .unwrap()
        .iter()
        .map(|contacts| contacts.account_id)
        .collect()
}

async fn set_contacts_enabled(ctx: &SyncCtx, enabled: bool) {
    ctx.db
        .write(move |conn| repo::jmap_contacts::set_enabled(conn, 1, enabled))
        .await
        .unwrap();
}

/// When the account's contacts last synced, as recorded.
async fn last_synced(ctx: &SyncCtx) -> Option<i64> {
    ctx.db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT last_synced_at FROM jmap_contact_accounts WHERE account_id = 1",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn contacts_turned_off_stay_and_wait() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, _server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![contact_card(
            "ada",
            "Ada",
            "ada@example.test",
            &["personal"],
        )],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    set_contacts_enabled(&ctx, false).await;
    // A sync long ago, so that a pass recording one would show.
    ctx.db
        .write(|conn| {
            conn.execute("UPDATE jmap_contact_accounts SET last_synced_at = 1", [])?;
            Ok(())
        })
        .await
        .unwrap();
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    let calls = mock.calls.lock().unwrap().len();
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // Nothing goes to the server, the contact waits as it is, and no sync
    // is recorded.
    assert_eq!(mock.calls.lock().unwrap().len(), calls);
    let ada = contact(&ctx, "Ada").await;
    assert_eq!(ada.details.emails[0].value, "ada@new.example");
    assert_eq!(sync_state(&ada), crate::models::ContactSync::Pending);
    assert_eq!(offered_contacts(&ctx).await, [1]);
    assert_eq!(last_synced(&ctx).await, Some(1));
    // Turned on again, the change goes up.
    set_contacts_enabled(&ctx, true).await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(mock.calls("ContactCard/set").len(), 1);
    assert!(last_synced(&ctx).await > Some(1));
    assert_eq!(
        sync_state(&contact(&ctx, "Ada").await),
        crate::models::ContactSync::Synced
    );
}

#[tokio::test]
async fn contacts_moved_from_carddav_link_the_same_cards() {
    let (_dir, ctx, _config) = fixture().await;
    // The account synced its contacts over CardDAV, which labels their
    // email addresses otherwise than JMAP does, and an edit of Bob's never
    // uploaded.
    ctx.db
        .write(|conn| {
            repo::carddav::upsert_config(
                conn,
                &repo::carddav::CardDavConfig {
                    account_id: 1,
                    kind: crate::models::CardDavKind::Generic,
                    base_url: "https://dav.example".into(),
                    username: "me".into(),
                    principal_url: None,
                    home_set_url: "https://dav.example/home/".into(),
                    enabled: true,
                    last_error: None,
                },
            )?;
            let book = repo::carddav::upsert_addressbook(
                conn,
                1,
                "https://dav.example/home/contacts/",
                Some("Contacts"),
                false,
            )?;
            for (id, name) in [("ada", "Ada"), ("bob", "Bob"), ("cyd", "Cyd")] {
                let document = vcard(
                    &format!("urn:uuid:{id}"),
                    name,
                    &format!("{id}@example.test"),
                )
                .replace("EMAIL:", "EMAIL;TYPE=INTERNET:");
                let card = crate::carddav::vcard::Card::parse(document)?;
                repo::carddav::apply_remote(
                    conn,
                    book,
                    &format!("/home/contacts/{id}.vcf"),
                    Some("e1"),
                    &card,
                )?;
            }
            Ok(())
        })
        .await
        .unwrap();
    edit_contact(&ctx, "Bob", |record| {
        record.details.emails[0].value = "bob@new.example".into();
    })
    .await;
    let (mock, _server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![
            contact_card("ada", "Ada", "ada@example.test", &["personal"]),
            contact_card("bob", "Bob", "bob@example.test", &["personal"]),
            contact_card("cyd", "Cyd", "cyd@example.test", &["personal"]),
        ],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(offered_contacts(&ctx).await, [1]);
    assert!(mock.calls("ContactCard/query").is_empty());
    // Disconnecting CardDAV keeps the contacts, and the server's cards
    // link them again instead of showing them twice. Cyd changes here
    // before they do.
    ctx.db
        .write(|conn| {
            let tx = conn.transaction()?;
            repo::carddav::disconnect(&tx, 1)?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    edit_contact(&ctx, "Cyd", |record| {
        record.details.emails[0].value = "cyd@new.example".into();
    })
    .await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let entries = ctx
        .db
        .read(|conn| {
            Ok(
                conn.query_row("SELECT COUNT(*) FROM contact_entries", [], |row| {
                    row.get::<_, i64>(0)
                })?,
            )
        })
        .await
        .unwrap();
    assert_eq!(entries, 3);
    // Ada, unchanged here, takes the server's card as it writes it.
    let ada = contact(&ctx, "Ada").await;
    assert_eq!(sync_state(&ada), crate::models::ContactSync::Synced);
    assert_eq!(ada.details.emails[0].label, "");
    // Bob's edit and Cyd's wait beside the server's cards for the user to
    // choose.
    for name in ["Bob", "Cyd"] {
        assert_eq!(
            sync_state(&contact(&ctx, name).await),
            crate::models::ContactSync::Conflict,
            "{name}"
        );
    }
}

fn book_names(books: &crate::models::JmapAddressBooks) -> Vec<&str> {
    books.books.iter().map(|book| book.name.as_str()).collect()
}

fn named<'a>(
    books: &'a crate::models::JmapAddressBooks,
    name: &str,
) -> &'a crate::models::JmapAddressBook {
    books.books.iter().find(|book| book.name == name).unwrap()
}

async fn change_books(
    mock: &Mock,
    change: crate::models::AddressBookChange,
) -> crate::error::Result<crate::models::JmapAddressBooks> {
    super::super::contacts::change_address_books(&mock.connected, &change).await
}

#[tokio::test]
async fn address_books_list_as_the_server_has_them() {
    let mut team = address_book("team", "Team", true);
    team["sortOrder"] = json!(1);
    team["shareWith"] = json!({"p2": {
        "mayRead": true, "mayWrite": false, "mayShare": false, "mayDelete": false
    }});
    let mut archive = address_book("archive", "archive", false);
    archive["myRights"] =
        json!({"mayRead": true, "mayWrite": false, "mayShare": false, "mayDelete": false});
    let (mock, server) = contacts_server(
        vec![team, address_book("personal", "Personal", true), archive],
        Vec::new(),
    );
    server.lock().unwrap().may_not_create = true;
    let mock = mock.start().await;
    let listed = super::super::contacts::address_books(&mock.connected)
        .await
        .unwrap();
    // By their order, then by name in any case.
    assert_eq!(book_names(&listed), ["archive", "Personal", "Team"]);
    assert!(!listed.may_create && listed.has_default);
    let archive = named(&listed, "archive");
    assert!(!archive.is_subscribed && !archive.may_write && !archive.may_delete);
    let personal = named(&listed, "Personal");
    assert!(personal.is_default && personal.is_subscribed);
    assert!(personal.may_write && personal.may_delete && !personal.shared);
    assert!(named(&listed, "Team").shared);
}

/// A server that predates `isDefault` has no default for the user to
/// choose.
#[tokio::test]
async fn address_books_may_have_no_default() {
    let mut personal = address_book("personal", "Personal", true);
    personal.as_object_mut().unwrap().remove("isDefault");
    let (mock, _server) = contacts_server(vec![personal], Vec::new());
    let mock = mock.start().await;
    let listed = super::super::contacts::address_books(&mock.connected)
        .await
        .unwrap();
    assert!(!listed.has_default);
    assert!(!named(&listed, "Personal").is_default);
}

#[tokio::test]
async fn address_book_changes_go_to_the_server_and_contacts_follow() {
    use crate::models::AddressBookChange::*;
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![
            address_book("personal", "Personal", true),
            address_book("team", "Team", true),
        ],
        vec![
            contact_card("ada", "Ada", "ada@example.test", &["personal"]),
            contact_card("bob", "Bob", "bob@example.test", &["team"]),
            contact_card("cyd", "Cyd", "cyd@example.test", &["personal", "team"]),
        ],
    );
    let mock = mock.start().await;
    let sync = || super::super::contacts::sync(&ctx, 1, &mock.connected);
    assert!(sync().await);
    let listed = super::super::contacts::address_books(&mock.connected)
        .await
        .unwrap();
    assert!(listed.may_create);

    let listed = change_books(
        &mock,
        Create {
            name: "Clients".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(book_names(&listed), ["Clients", "Personal", "Team"]);
    let clients = named(&listed, "Clients");
    assert!(clients.is_subscribed && !clients.is_default && clients.may_write);
    assert_eq!(
        mock.calls("AddressBook/set")[0]["create"]["book"]["name"],
        "Clients"
    );

    let listed = change_books(
        &mock,
        Rename {
            id: "team".into(),
            name: "Team A".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(book_names(&listed), ["Clients", "Personal", "Team A"]);
    sync().await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada", "ada@example.test", "Personal"),
            saved("Bob", "bob@example.test", "Team A"),
            saved("Cyd", "cyd@example.test", "Personal, Team A"),
        ]
    );

    // The default takes new contacts. A server may keep its default, as it
    // does for an address book it doesn't have, and says nothing then.
    let listed = change_books(&mock, MakeDefault { id: "team".into() })
        .await
        .unwrap();
    assert!(named(&listed, "Team A").is_default);
    assert!(!named(&listed, "Personal").is_default);
    let kept = change_books(&mock, MakeDefault { id: "gone".into() })
        .await
        .unwrap();
    assert_eq!(kept, listed);
    sync().await;
    let defaults = ctx
        .db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT remote_id FROM jmap_address_books WHERE is_default = 1")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(defaults, ["team"]);

    // Unsubscribed, its contacts stay on the server, and subscribed again,
    // they come back. Cyd stays for Personal, and still names Team A, where
    // a change to Cyd goes too.
    let hidden = Subscribe {
        id: "team".into(),
        subscribed: false,
    };
    assert!(!named(&change_books(&mock, hidden).await.unwrap(), "Team A").is_subscribed);
    sync().await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada", "ada@example.test", "Personal"),
            saved("Cyd", "cyd@example.test", "Personal, Team A"),
        ]
    );
    let shown = Subscribe {
        id: "team".into(),
        subscribed: true,
    };
    change_books(&mock, shown).await.unwrap();
    sync().await;
    assert_eq!(saved_contacts(&ctx).await.len(), 3);

    // Deleted with the contacts that were only in it.
    let listed = change_books(&mock, Delete { id: "team".into() })
        .await
        .unwrap();
    assert_eq!(book_names(&listed), ["Clients", "Personal"]);
    let set = mock.calls("AddressBook/set");
    assert_eq!(set.last().unwrap()["onDestroyRemoveContents"], true);
    sync().await;
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada", "ada@example.test", "Personal"),
            saved("Cyd", "cyd@example.test", "Personal"),
        ]
    );

    // A change the server refuses says why.
    server.lock().unwrap().refuse_books =
        Some(json!({"type": "forbidden", "description": "Not yours to change"}));
    let renamed = Rename {
        id: "personal".into(),
        name: "Mine".into(),
    };
    let error = change_books(&mock, renamed).await.unwrap_err();
    assert!(error.to_string().contains("Not yours to change"), "{error}");
    server.lock().unwrap().refuse_books = Some(json!({"type": "forbidden"}));
    let error = change_books(
        &mock,
        Create {
            name: "More".into(),
        },
    )
    .await
    .unwrap_err();
    assert!(
        error.to_string().contains("refused the change: forbidden"),
        "{error}"
    );
    // Cyrus keeps the user subscribed to their own address books.
    server.lock().unwrap().refuse_books =
        Some(json!({"type": "invalidProperties", "properties": ["isSubscribed"]}));
    let hidden = Subscribe {
        id: "personal".into(),
        subscribed: false,
    };
    let error = change_books(&mock, hidden).await.unwrap_err();
    assert!(
        error.to_string().contains("always keeps it synced"),
        "{error}"
    );
    mock.task.abort();
}

#[tokio::test]
async fn servers_without_contacts_are_left_alone() {
    let (_dir, ctx, _config) = fixture().await;
    let mock = MockJmap::default().start().await;
    assert_eq!(
        super::super::contacts::remote_account(&mock.connected),
        None
    );
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert!(mock.calls("request").is_empty());
    assert!(saved_contacts(&ctx).await.is_empty());
}

/// The saved contact named `name`.
async fn contact(ctx: &SyncCtx, name: &str) -> crate::models::ContactRecord {
    let name = name.to_owned();
    ctx.db
        .read(move |conn| {
            let id: i64 = conn.query_row(
                "SELECT id FROM contact_entries WHERE name = ?1",
                [&name],
                |row| row.get(0),
            )?;
            Ok(repo::contacts::get_record(conn, id)?.unwrap())
        })
        .await
        .unwrap()
}

/// Edits the saved contact named `name` as the contacts screen does.
async fn edit_contact(
    ctx: &SyncCtx,
    name: &str,
    change: impl FnOnce(&mut crate::models::ContactRecord) + Send + 'static,
) {
    let mut record = contact(ctx, name).await;
    change(&mut record);
    ctx.db
        .write(move |conn| {
            repo::contact_entries::save(conn, &record)?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Saves a contact made on this device for account 1, as the contacts
/// screen does.
async fn new_contact(ctx: &SyncCtx, document: String) -> i64 {
    ctx.db
        .write(move |conn| {
            let card = crate::carddav::vcard::Card::parse(document)?;
            let id = repo::contact_entries::store(conn, None, &card)?;
            assert!(repo::jmap_contacts::attach_new_contact(conn, 1, id)?);
            Ok(id)
        })
        .await
        .unwrap()
}

fn vcard(uid: &str, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:{name}\r\nEMAIL:{email}\r\nEND:VCARD\r\n"
    )
}

fn sync_state(record: &crate::models::ContactRecord) -> crate::models::ContactSync {
    record.details.sync.clone()
}

#[tokio::test]
async fn contact_edits_upload_and_read_back() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![contact_card(
            "ada",
            "Ada",
            "ada@example.test",
            &["personal"],
        )],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let ada = contact(&ctx, "Ada").await;
    assert!(!ada.details.read_only);
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    assert_eq!(
        sync_state(&contact(&ctx, "Ada").await),
        crate::models::ContactSync::Pending
    );
    let mut events = ctx.bus.subscribe();
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    // Only what changed goes up, in the state the cards synced to.
    let set = mock.calls("ContactCard/set");
    assert_eq!(set.len(), 1);
    assert_eq!(
        set[0]["update"],
        json!({"ada": {"emails/e1/address": "ada@new.example"}})
    );
    assert_eq!(set[0]["ifInState"], "s1");
    assert_eq!(
        server.lock().unwrap().cards[0]["emails"]["e1"]["address"],
        "ada@new.example"
    );
    // The sync looked for changes before the upload, and read back what
    // the server stored after it.
    assert_eq!(mock.calls("ContactCard/changes").len(), 2);
    let ada = contact(&ctx, "Ada").await;
    assert_eq!(ada.email, "ada@new.example");
    assert_eq!(sync_state(&ada), crate::models::ContactSync::Synced);
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::ContactsUpdated { account_id: 1 })
    ));
    // Nothing waits any more.
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(mock.calls("ContactCard/set").len(), 1);
}

#[tokio::test]
async fn new_and_deleted_contacts_upload() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![
            address_book("team", "Team", true),
            address_book("personal", "Personal", true),
        ],
        vec![contact_card(
            "ada",
            "Ada",
            "ada@example.test",
            &["personal"],
        )],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // A contact made here goes to the default address book.
    new_contact(&ctx, vcard("urn:uuid:bob", "Bob", "bob@example.test")).await;
    let ada = contact(&ctx, "Ada").await;
    ctx.db
        .write(move |conn| repo::contact_entries::delete(conn, ada.id, ada.details.revision))
        .await
        .unwrap();
    // A deletion waits hidden.
    let (kept, listed) = ctx
        .db
        .read(|conn| {
            let count = |sql: &str| conn.query_row(sql, [], |row| row.get::<_, i64>(0));
            Ok((
                count("SELECT COUNT(*) FROM contact_entries")?,
                count("SELECT COUNT(*) FROM contact_directory")?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((kept, listed), (2, 1));
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let set = &mock.calls("ContactCard/set")[0];
    assert_eq!(set["destroy"], json!(["ada"]));
    let created = set["create"].as_object().unwrap().values().next().unwrap();
    assert_eq!(created["uid"], "urn:uuid:bob");
    assert_eq!(created["version"], "2.0");
    assert_eq!(created["addressBookIds"], json!({"personal": true}));
    assert_eq!(
        server.lock().unwrap().cards[0]["emails"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .unwrap()["address"],
        "bob@example.test"
    );
    let bob = contact(&ctx, "Bob").await;
    assert_eq!(sync_state(&bob), crate::models::ContactSync::Synced);
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Bob", "bob@example.test", "Personal")]
    );
    let remote: Option<String> = ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT remote_id FROM jmap_cards WHERE entry_id = ?1",
                [bob.id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(remote.as_deref(), Some("new1"));
}

#[tokio::test]
async fn cyrus_3_12_takes_a_new_card_in_its_one_address_book() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(vec![address_book("personal", "Personal", true)], vec![]);
    server.lock().unwrap().one_book = true;
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    new_contact(&ctx, vcard("urn:uuid:bob", "Bob", "bob@example.test")).await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // The account capability is from before RFC 9610, so the card goes as
    // Cyrus 3.12 reads it.
    let created = |set: &Value| {
        set["create"]
            .as_object()
            .unwrap()
            .values()
            .next()
            .cloned()
            .unwrap()
    };
    let set = mock.calls("ContactCard/set");
    assert_eq!(set.len(), 1);
    let bob = created(&set[0]);
    assert_eq!(bob["version"], "1.0");
    assert_eq!(bob["addressBookId"], "personal");
    assert!(bob.get("addressBookIds").is_none());
    assert_eq!(
        sync_state(&contact(&ctx, "Bob").await),
        crate::models::ContactSync::Synced
    );
    // So does the next one, as the server's cards show.
    new_contact(&ctx, vcard("urn:uuid:cyd", "Cyd", "cyd@example.test")).await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let set = mock.calls("ContactCard/set");
    assert_eq!(set.len(), 2);
    assert_eq!(created(&set[1])["addressBookId"], "personal");
}

#[tokio::test]
async fn cyrus_takes_a_new_card_of_version_1_0() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(vec![address_book("personal", "Personal", true)], vec![]);
    server.lock().unwrap().version_one = true;
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    new_contact(&ctx, vcard("urn:uuid:bob", "Bob", "bob@example.test")).await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // Refused for version 2.0, the card goes again as version 1.0, still in
    // the address books RFC 9610 names.
    let set = mock.calls("ContactCard/set");
    assert_eq!(set.len(), 2);
    let created = set[1]["create"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert_eq!(created["version"], "1.0");
    assert_eq!(created["addressBookIds"], json!({"personal": true}));
    assert!(created.get("addressBookId").is_none());
    assert_eq!(
        sync_state(&contact(&ctx, "Bob").await),
        crate::models::ContactSync::Synced
    );
}

#[tokio::test]
async fn stalwart_takes_a_new_card_without_its_vcard_members() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(vec![address_book("personal", "Personal", true)], vec![]);
    server.lock().unwrap().refuse_conversion = true;
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    new_contact(
        &ctx,
        "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:bob\r\nFN:Bob\r\nEMAIL:bob@example.test\r\n\
         X-SHOE-SIZE:44\r\nEND:VCARD\r\n"
            .into(),
    )
    .await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let set = mock.calls("ContactCard/set");
    assert_eq!(set.len(), 2);
    let first = set[0]["create"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert!(first.get("vCardProps").is_some());
    let second = set[1]["create"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert!(second.get("vCardProps").is_none());
    assert_eq!(second["version"], "2.0");
    assert_eq!(
        sync_state(&contact(&ctx, "Bob").await),
        crate::models::ContactSync::Synced
    );
}

#[tokio::test]
async fn server_changes_meanwhile_merge_or_wait_for_a_choice() {
    let (_dir, ctx, _config) = fixture().await;
    let mut ada = contact_card("ada", "Ada", "ada@example.test", &["personal"]);
    ada["phones"] = json!({"p1": {"number": "+1 555 0100"}});
    let (mock, server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![ada.clone()],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // Different members merge, and only the edit goes up.
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    ada["phones"]["p1"]["number"] = json!("+1 555 0199");
    server.lock().unwrap().put_card(ada.clone());
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let set = mock.calls("ContactCard/set");
    assert_eq!(
        set[0]["update"],
        json!({"ada": {"emails/e1/address": "ada@new.example"}})
    );
    let record = contact(&ctx, "Ada").await;
    assert_eq!(
        (record.email.as_str(), record.phone.as_str()),
        ("ada@new.example", "+1 555 0199")
    );
    // The same member changed both ways waits for the user.
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@mine.example".into();
    })
    .await;
    {
        let mut server = server.lock().unwrap();
        let mut card = server.cards[0].clone();
        card["emails"]["e1"]["address"] = json!("ada@theirs.example");
        server.put_card(card);
    }
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(mock.calls("ContactCard/set").len(), 1);
    let record = contact(&ctx, "Ada").await;
    assert_eq!(sync_state(&record), crate::models::ContactSync::Conflict);
    assert_eq!(record.email, "ada@mine.example");
    // Keeping this device's version uploads it over the server's.
    let (id, revision) = (record.id, record.details.revision);
    ctx.db
        .write(move |conn| {
            assert!(repo::jmap_contacts::resolve_conflict(
                conn, id, revision, true
            )?);
            Ok(())
        })
        .await
        .unwrap();
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let set = mock.calls("ContactCard/set");
    assert_eq!(
        set[1]["update"],
        json!({"ada": {"emails/e1/address": "ada@mine.example"}})
    );
    assert_eq!(
        sync_state(&contact(&ctx, "Ada").await),
        crate::models::ContactSync::Synced
    );
}

#[tokio::test]
async fn changes_go_again_when_the_cards_changed_meanwhile() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![contact_card(
            "ada",
            "Ada",
            "ada@example.test",
            &["personal"],
        )],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    server.lock().unwrap().mismatches = 1;
    assert!(super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(mock.calls("ContactCard/set").len(), 2);
    assert_eq!(
        sync_state(&contact(&ctx, "Ada").await),
        crate::models::ContactSync::Synced
    );
    // A sync gives up after a few, and the change waits.
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@later.example".into();
    })
    .await;
    server.lock().unwrap().mismatches = 10;
    assert!(!super::super::contacts::sync(&ctx, 1, &mock.connected).await);
    assert_eq!(
        sync_state(&contact(&ctx, "Ada").await),
        crate::models::ContactSync::Pending
    );
}

#[tokio::test]
async fn contact_edits_after_new_contacts_wait_for_changes_made_between() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut mock, server) =
        contacts_server(vec![address_book("personal", "Personal", true)], Vec::new());
    // Each change goes in a call of its own.
    mock.max_objects_in_set = Some(1);
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // A new contact the server can't take yet waits, made before one that
    // comes from the server, which then changes here.
    new_contact(&ctx, vcard("urn:uuid:bob", "Bob", "bob@example.test")).await;
    {
        let mut server = server.lock().unwrap();
        server.refuse_call = Some("Bob");
        server.put_card(contact_card(
            "ada",
            "Ada",
            "ada@example.test",
            &["personal"],
        ));
    }
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    // Another device changes the same address as the new contact goes up,
    // so the call that takes it went over a state this device hasn't seen.
    {
        let mut server = server.lock().unwrap();
        server.refuse_call = None;
        server.before_set = Some(|server| {
            let mut ada = server
                .cards
                .iter()
                .find(|card| card["id"] == "ada")
                .unwrap()
                .clone();
            ada["emails"]["e1"]["address"] = json!("ada@other.example");
            server.put_card(ada);
        });
    }
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let sets = mock.calls("ContactCard/set");
    let last = sets.last().unwrap();
    assert!(last.get("update").is_none(), "{last}");
    // So the edit waited for a pull, and both versions stay for the user
    // to choose from.
    let address = server
        .lock()
        .unwrap()
        .cards
        .iter()
        .find(|card| card["id"] == "ada")
        .map(|card| card["emails"]["e1"]["address"].clone());
    assert_eq!(address, Some(json!("ada@other.example")));
    assert_eq!(
        sync_state(&contact(&ctx, "Ada").await),
        crate::models::ContactSync::Conflict
    );
    assert_eq!(
        sync_state(&contact(&ctx, "Bob").await),
        crate::models::ContactSync::Synced
    );
}

#[tokio::test]
async fn contact_changes_of_a_call_turned_down_whole_go_again_one_by_one() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) =
        contacts_server(vec![address_book("personal", "Personal", true)], Vec::new());
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // A contact the server can't take turns down the call it goes in.
    server.lock().unwrap().refuse_call = Some("Broken");
    new_contact(&ctx, vcard("urn:uuid:bob", "Bob", "bob@example.test")).await;
    new_contact(
        &ctx,
        vcard("urn:uuid:broken", "Broken", "broken@example.test"),
    )
    .await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let sizes = mock
        .calls("ContactCard/set")
        .iter()
        .map(|set| set["create"].as_object().map_or(0, |create| create.len()))
        .collect::<Vec<_>>();
    assert_eq!(sizes, [2, 1, 1]);
    // The other one went up, and the one refused waits, its reason told.
    assert_eq!(
        sync_state(&contact(&ctx, "Bob").await),
        crate::models::ContactSync::Synced
    );
    assert_eq!(
        sync_state(&contact(&ctx, "Broken").await),
        crate::models::ContactSync::Failed("can't take Broken".into())
    );
}

#[tokio::test]
async fn a_new_contact_the_server_has_already_links_to_its_card() {
    let (_dir, ctx, _config) = fixture().await;
    let (mock, server) = contacts_server(
        vec![
            address_book("personal", "Personal", true),
            address_book("team", "Team", false),
        ],
        vec![contact_card("zed", "Zed", "zed@example.test", &["team"])],
    );
    let mock = mock.start().await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    // The server created the card, and the answer got lost.
    new_contact(&ctx, vcard("urn:uuid:bob", "Bob", "bob@example.test")).await;
    server.lock().unwrap().put_card(contact_card(
        "bob",
        "Bob",
        "bob@example.test",
        &["personal"],
    ));
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert!(mock.calls("ContactCard/set").is_empty());
    assert_eq!(saved_contacts(&ctx).await.len(), 1);
    assert_eq!(
        sync_state(&contact(&ctx, "Bob").await),
        crate::models::ContactSync::Synced
    );
    // One the server keeps where the user doesn't see it stays apart.
    new_contact(&ctx, vcard("urn:uuid:zed", "Zed", "zed@example.test")).await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(mock.calls("ContactCard/set").len(), 1);
    assert_eq!(mock.calls("ContactCard/query").len(), 2);
    let zed = contact(&ctx, "Zed").await;
    assert!(matches!(
        sync_state(&zed),
        crate::models::ContactSync::Failed(reason) if reason.contains("already exists")
    ));
    assert!(!zed.details.read_only);
    assert_eq!(server.lock().unwrap().cards.len(), 2);
    // It goes again with each sync, which the server refuses again.
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(mock.calls("ContactCard/set").len(), 2);
    assert_eq!(saved_contacts(&ctx).await.len(), 2);
}

#[tokio::test]
async fn contact_photos_come_once() {
    let (_dir, ctx, _config) = fixture().await;
    let mut ada = contact_card("ada", "Ada", "ada@example.test", &["personal"]);
    ada["media"] = json!({"p1": {"kind": "photo", "blobId": "photo-1", "mediaType": "image/png"}});
    let (mut mock, server) = contacts_server(
        vec![address_book("personal", "Personal", true)],
        vec![ada.clone()],
    );
    mock.blobs = vec![("photo-1", "first photo"), ("photo-2", "second photo")];
    let mock = mock.start().await;
    let photo = |ctx: &SyncCtx| {
        let db = ctx.db.clone();
        async move {
            db.read(|conn| {
                let hash: Option<String> = conn.query_row(
                    "SELECT photo_hash FROM contact_entries WHERE name = 'Ada'",
                    [],
                    |row| row.get(0),
                )?;
                match hash {
                    Some(hash) => repo::contact_entries::photo_bytes(conn, &hash),
                    None => Ok(None),
                }
            })
            .await
            .unwrap()
        }
    };
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(photo(&ctx).await.as_deref(), Some(&b"first photo"[..]));
    assert_eq!(*mock.downloads.lock().unwrap(), ["photo-1"]);
    // Listed again, the card keeps the photo it has.
    {
        let mut server = server.lock().unwrap();
        let card = server.cards[0].clone();
        server.put_card(card);
        server.forgotten = server.card_log.len();
    }
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(mock.calls("ContactCard/query").len(), 2);
    assert_eq!(mock.downloads.lock().unwrap().len(), 1);
    // An edit leaves the photo alone, and a new one comes in.
    edit_contact(&ctx, "Ada", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    let set = mock.calls("ContactCard/set");
    assert_eq!(
        set[0]["update"],
        json!({"ada": {"emails/e1/address": "ada@new.example"}})
    );
    assert_eq!(mock.downloads.lock().unwrap().len(), 1);
    {
        let mut server = server.lock().unwrap();
        let mut card = server.cards[0].clone();
        card["media"]["p1"]["blobId"] = json!("photo-2");
        server.put_card(card);
    }
    super::super::contacts::sync(&ctx, 1, &mock.connected).await;
    assert_eq!(photo(&ctx).await.as_deref(), Some(&b"second photo"[..]));
    assert_eq!(*mock.downloads.lock().unwrap(), ["photo-1", "photo-2"]);
}

/// What the contacts screen shows of a contact. The keys of its values,
/// which name the vCard lines they came from, are left out.
fn shown(record: &crate::models::ContactRecord) -> Vec<String> {
    let values = |values: &[crate::models::ContactValue]| {
        values
            .iter()
            .map(|value| format!("{} ({}, {})", value.value, value.label, value.preference))
            .collect::<Vec<_>>()
            .join("; ")
    };
    vec![
        record.name.clone(),
        values(&record.details.emails),
        values(&record.details.phones),
        record.company.clone(),
        record.job_title.clone(),
        record.website.clone(),
        record.birthday.clone(),
        record.postal_address.clone(),
        record.notes.clone(),
        record.tags.clone(),
        format!("{:?}", record.details.photo_hash),
    ]
}

/// A call another client of the account makes.
async fn elsewhere(c: &ConnectedClient, method: &str, arguments: Value) -> Value {
    let using = ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:contacts"];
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

/// The server's card of the saved contact `entry`, or None once it's gone.
async fn card_of(ctx: &SyncCtx, c: &ConnectedClient, entry: i64) -> Option<Value> {
    let id: String = ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT remote_id FROM jmap_cards WHERE entry_id = ?1",
                [entry],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    card_on_server(c, &id).await
}

async fn card_on_server(c: &ConnectedClient, id: &str) -> Option<Value> {
    let account = super::super::contacts::remote_account(c).unwrap();
    let mut answer = elsewhere(
        c,
        "ContactCard/get",
        json!({"accountId": account, "ids": [id]}),
    )
    .await;
    answer["list"].as_array_mut().unwrap().pop()
}

/// A full card as a phone writes one, with a photo and a property of its
/// own, which Stalwart doesn't take.
const ADA: &str = "BEGIN:VCARD\r\nVERSION:4.0\r\n\
UID:urn:uuid:0d6a4c6e-7f3c-4c1e-9a51-6a1f5d0e8a01\r\n\
FN:Ada Lovelace\r\nN:Lovelace;Ada;;Countess;\r\nNICKNAME:Ada\r\n\
EMAIL;TYPE=work;PREF=1:ada@example.test\r\nEMAIL;TYPE=home:ada@home.example\r\n\
TEL;VALUE=uri;TYPE=cell:tel:+44-20-7946-0000\r\nTEL;TYPE=work,voice:+44 20 7946 0001\r\n\
ADR;TYPE=home:;;12 St James's Square;London;;SW1Y 4JH;United Kingdom\r\n\
ORG:Analytical Engines;Research\r\nTITLE:Programmer\r\nBDAY:18151210\r\n\
URL:https://example.test/ada\r\nNOTE:First program\\, Note G.\r\nCATEGORIES:math,pioneers\r\n\
X-PHONE-RINGTONE:chime\r\n\
PHOTO:data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=\r\n\
END:VCARD\r\n";

/// The loopback address of the disposable Stalwart or Cyrus of the opt-in
/// tests, with the user and password that the variables `user` and
/// `password` name.
fn real_server(user: &str, password: &str) -> (String, String, String) {
    let var = |name: &str| std::env::var(name).unwrap();
    let url = var("FLECTAR_CONTACTS_TEST_URL");
    assert!(
        url.starts_with("http://127.0.0.1:"),
        "Only a disposable loopback server is allowed"
    );
    (url, var(user), var(password))
}

/// Contacts, their edits and address books both ways with a real Stalwart
/// or Cyrus. Opt-in: it needs a disposable account of one that has only its
/// default address book, on loopback, named by FLECTAR_CONTACTS_TEST_URL,
/// FLECTAR_CONTACTS_TEST_USER and FLECTAR_CONTACTS_TEST_PASSWORD. Never point
/// it at an account whose contacts matter.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_takes_contacts_and_address_books_both_ways() {
    use super::super::contacts;
    use crate::models::AddressBookChange::*;
    use crate::models::ContactSync::Synced;
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_USER",
        "FLECTAR_CONTACTS_TEST_PASSWORD",
    );
    let c = client::connect_with(&user, &user, &password, &url, None)
        .await
        .unwrap();
    let account = contacts::remote_account(&c).unwrap();
    let cyrus = c
        .client
        .session()
        .has_capability("https://cyrusimap.org/ns/jmap/contacts");
    let (_dir, ctx, _config) = fixture().await;

    // A new account has its default address book alone, which Cyrus keeps.
    let listed = contacts::address_books(&c).await.unwrap();
    assert!(listed.may_create && listed.has_default, "{listed:?}");
    let [personal] = &listed.books[..] else {
        panic!("not a new account: {listed:?}")
    };
    assert!(personal.is_default && personal.is_subscribed && personal.may_write);
    assert_eq!(personal.may_delete, !cyrus);
    assert!(!personal.shared);
    let personal = personal.clone();
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert!(saved_contacts(&ctx).await.is_empty());

    // A contact made here goes up whole, photo and all, and reads back the
    // same.
    let ada = new_contact(&ctx, ADA.into()).await;
    let made = contact(&ctx, "Ada Lovelace").await;
    assert!(made.details.photo_hash.is_some());
    assert!(contacts::sync(&ctx, 1, &c).await);
    let synced = contact(&ctx, "Ada Lovelace").await;
    assert_eq!(sync_state(&synced), Synced);
    assert_eq!(shown(&synced), shown(&made));
    let card = card_of(&ctx, &c, ada).await.unwrap();
    assert_eq!(card["uid"], "urn:uuid:0d6a4c6e-7f3c-4c1e-9a51-6a1f5d0e8a01");
    assert_eq!(card["addressBookIds"], json!({&personal.id: true}));

    // An edit here changes only what changed.
    edit_contact(&ctx, "Ada Lovelace", |record| {
        record.details.emails[0].value = "ada@new.example".into();
    })
    .await;
    assert!(contacts::sync(&ctx, 1, &c).await);
    let edited = contact(&ctx, "Ada Lovelace").await;
    assert_eq!(sync_state(&edited), Synced);
    assert_eq!(edited.email, "ada@new.example");
    let mut expected = shown(&synced);
    expected[1] = expected[1].replace("ada@example.test", "ada@new.example");
    assert_eq!(shown(&edited), expected);
    let after = card_of(&ctx, &c, ada).await.unwrap();
    let addresses = |card: &Value| {
        let mut addresses = card["emails"]
            .as_object()
            .unwrap()
            .values()
            .map(|email| email["address"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        addresses.sort();
        addresses
    };
    assert_eq!(addresses(&after), ["ada@home.example", "ada@new.example"]);
    // Cyrus stamps the edit, and gives the same photo a new blob.
    let rest = |card: &Value| {
        let mut card = card.clone();
        let members = card.as_object_mut().unwrap();
        members.remove("emails");
        members.remove("updated");
        for medium in members["media"].as_object_mut().unwrap().values_mut() {
            medium.as_object_mut().unwrap().remove("blobId");
        }
        card
    };
    assert_eq!(rest(&after), rest(&card));

    // A card another client makes comes here, as Stalwart turns a phone's
    // vCard into one, and so do its changes and its removal.
    let made = elsewhere(
        &c,
        "ContactCard/set",
        json!({"accountId": account, "create": {"grace": {
            "@type": "Card", "version": "1.0", "uid": "phone-card-1",
            "addressBookIds": {&personal.id: true},
            "name": {"full": "Grace Hopper", "components": [
                {"kind": "surname", "value": "Hopper"},
                {"kind": "given", "value": "Grace"},
                {"kind": "given2", "value": "Brewster Murray"},
                {"kind": "title", "value": "Rear Admiral"}
            ]},
            "emails": {"k1": {"address": "grace@navy.example", "contexts": {"work": true}}},
            "phones": {"k1": {"number": "+1 555 0100", "features": {"mobile": true}}},
            "addresses": {"k1": {"contexts": {"private": true}, "components": [
                {"kind": "name", "value": "1 Navy Way"},
                {"kind": "locality", "value": "Arlington"},
                {"kind": "region", "value": "VA"},
                {"kind": "postcode", "value": "22202"},
                {"kind": "country", "value": "USA"}
            ]}},
            "organizations": {"k1": {"name": "US Navy", "units": [{"name": "Computing"}]}},
            "titles": {"k1": {"name": "Rear Admiral", "kind": "title"}},
            "anniversaries": {"k1": {"kind": "birth", "date": {
                "@type": "PartialDate", "year": 1906, "month": 12, "day": 9
            }}},
            "notes": {"k1": {"note": "Wrote the first compiler, A-0."}},
            "links": {"k1": {"uri": "https://example.test/grace", "label": "Homepage"}},
            "keywords": {"Navy": true, "Pioneers": true}
        }}}),
    )
    .await;
    let grace = made["created"]["grace"]["id"].as_str().unwrap().to_owned();
    assert!(contacts::sync(&ctx, 1, &c).await);
    let saved_grace = contact(&ctx, "Grace Hopper").await;
    assert_eq!(saved_grace.email, "grace@navy.example");
    assert_eq!(saved_grace.phone, "+1 555 0100");
    assert_eq!(saved_grace.company, "US Navy");
    assert_eq!(saved_grace.job_title, "Rear Admiral");
    assert_eq!(saved_grace.website, "https://example.test/grace");
    assert_eq!(saved_grace.birthday, "19061209");
    assert!(
        saved_grace.postal_address.contains("1 Navy Way"),
        "{saved_grace:?}"
    );
    assert_eq!(saved_grace.notes, "Wrote the first compiler, A-0.");
    assert!(!saved_grace.details.read_only);
    elsewhere(
        &c,
        "ContactCard/set",
        json!({"accountId": account, "update": {&grace: {
            "emails/k1/address": "grace@new.example"
        }}}),
    )
    .await;
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert_eq!(
        contact(&ctx, "Grace Hopper").await.email,
        "grace@new.example"
    );
    elsewhere(
        &c,
        "ContactCard/set",
        json!({"accountId": account, "destroy": [&grace]}),
    )
    .await;
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Ada Lovelace", "ada@new.example", &personal.name)]
    );

    // A new address book takes new contacts once it's the default.
    let listed = contacts::change_address_books(
        &c,
        &Create {
            name: "Team".into(),
        },
    )
    .await
    .unwrap();
    let team = named(&listed, "Team").clone();
    assert!(team.is_subscribed && !team.is_default);
    assert!(team.may_write && team.may_delete && !team.shared);
    let listed = contacts::change_address_books(
        &c,
        &MakeDefault {
            id: team.id.clone(),
        },
    )
    .await
    .unwrap();
    assert!(named(&listed, "Team").is_default);
    assert!(!named(&listed, &personal.name).is_default);
    assert!(contacts::sync(&ctx, 1, &c).await);
    let bob = new_contact(&ctx, vcard("urn:uuid:bob-1", "Bob", "bob@example.test")).await;
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert_eq!(sync_state(&contact(&ctx, "Bob").await), Synced);
    assert_eq!(
        card_of(&ctx, &c, bob).await.unwrap()["addressBookIds"],
        json!({&team.id: true})
    );

    // Renamed, its contacts say so.
    let renamed = Rename {
        id: team.id.clone(),
        name: "Team A".into(),
    };
    contacts::change_address_books(&c, &renamed).await.unwrap();
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert_eq!(
        saved_contacts(&ctx).await,
        [
            saved("Ada Lovelace", "ada@new.example", &personal.name),
            saved("Bob", "bob@example.test", "Team A"),
        ]
    );

    // Unsubscribed, its contacts hide here, and subscribed again, they come
    // back, unless the server keeps the user subscribed to their own
    // address books, as Cyrus does.
    contacts::change_address_books(
        &c,
        &MakeDefault {
            id: personal.id.clone(),
        },
    )
    .await
    .unwrap();
    let hidden = Subscribe {
        id: team.id.clone(),
        subscribed: false,
    };
    if cyrus {
        let error = contacts::change_address_books(&c, &hidden)
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("always keeps it synced"),
            "{error}"
        );
    } else {
        let listed = contacts::change_address_books(&c, &hidden).await.unwrap();
        assert!(!named(&listed, "Team A").is_subscribed);
        assert!(contacts::sync(&ctx, 1, &c).await);
        assert_eq!(
            saved_contacts(&ctx).await,
            [saved("Ada Lovelace", "ada@new.example", &personal.name)]
        );
        let shown_again = Subscribe {
            id: team.id.clone(),
            subscribed: true,
        };
        contacts::change_address_books(&c, &shown_again)
            .await
            .unwrap();
        assert!(contacts::sync(&ctx, 1, &c).await);
    }
    assert_eq!(saved_contacts(&ctx).await.len(), 2);

    // Deleted, it takes its contacts along.
    let bob = contact(&ctx, "Bob").await.id;
    let listed = contacts::change_address_books(
        &c,
        &Delete {
            id: team.id.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(book_names(&listed), [personal.name.as_str()]);
    let bob_card = ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT remote_id FROM jmap_cards WHERE entry_id = ?1",
                [bob],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert_eq!(
        saved_contacts(&ctx).await,
        [saved("Ada Lovelace", "ada@new.example", &personal.name)]
    );
    assert_eq!(card_on_server(&c, &bob_card).await, None);

    // A contact deleted here goes from the server.
    let gone = contact(&ctx, "Ada Lovelace").await;
    let ada_card = card_of(&ctx, &c, ada).await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    ctx.db
        .write(move |conn| repo::contact_entries::delete(conn, gone.id, gone.details.revision))
        .await
        .unwrap();
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert!(saved_contacts(&ctx).await.is_empty());
    assert_eq!(card_on_server(&c, &ada_card).await, None);
}

/// A card as a phone sends it over CardDAV, with Apple's labels.
const GRACE: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\n\
PRODID:-//Apple Inc.//iPhone OS 18.1//EN\r\n\
N:Hopper;Grace;Brewster Murray;Rear Admiral;\r\nFN:Grace Hopper\r\n\
ORG:US Navy;Computing;\r\nTITLE:Rear Admiral\r\n\
EMAIL;type=INTERNET;type=WORK;type=pref:grace@navy.example\r\n\
TEL;type=CELL;type=VOICE;type=pref:+1 555 0100\r\nTEL;type=WORK;type=VOICE:+1 555 0101\r\n\
item1.ADR;type=HOME;type=pref:;;1 Navy Way;Arlington;VA;22202;United States\r\n\
item1.X-ABADR:us\r\n\
item2.URL;type=pref:https://example.test/grace\r\nitem2.X-ABLabel:_$!<HomePage>!$_\r\n\
BDAY;VALUE=date:1906-12-09\r\nNOTE:Wrote the first compiler\\, A-0.\r\n\
CATEGORIES:Navy,Pioneers\r\nUID:5B8E3D9C-0F7A-4C1E-9D2B-6F3A1C0E8B42\r\nEND:VCARD\r\n";

/// Contacts that synced with a real server over CardDAV show the same
/// cards over JMAP after the switch, once each, without conflicts and as
/// they were, whether they were made here, sent from a phone over CardDAV
/// or made by another client over JMAP. Opt-in like
/// [`real_server_takes_contacts_and_address_books_both_ways`], on a second
/// such account, named by FLECTAR_CONTACTS_TEST_OTHER_USER and
/// FLECTAR_CONTACTS_TEST_OTHER_PASSWORD, as the two tests run at once.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_contacts_switch_from_carddav_without_copies() {
    use super::super::contacts;
    use crate::carddav::http::{DavAuth, HttpTransport, Transport};
    use crate::models::ContactSync::Synced;
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_OTHER_USER",
        "FLECTAR_CONTACTS_TEST_OTHER_PASSWORD",
    );
    let c = client::connect_with(&user, &user, &password, &url, None)
        .await
        .unwrap();
    let account = contacts::remote_account(&c).unwrap();
    let (_dir, ctx, _config) = fixture().await;

    // The account's contacts sync over CardDAV, set up as the CardDAV
    // settings do it.
    let dav = HttpTransport::new(
        crate::net::proxy::Owner::Account(1),
        DavAuth::Basic(user.clone(), password),
        &url,
    )
    .unwrap();
    let found = crate::carddav::discovery::discover(&dav, &url)
        .await
        .unwrap();
    let [book] = &found.addressbooks[..] else {
        panic!("not a new account: {found:?}")
    };
    let grace_url = format!("{}/grace.vcf", book.url.trim_end_matches('/'));
    let config = repo::carddav::CardDavConfig {
        account_id: 1,
        kind: crate::models::CardDavKind::Generic,
        base_url: url,
        username: user,
        principal_url: found.principal_url.clone(),
        home_set_url: found.home_set_url.clone(),
        enabled: true,
        last_error: None,
    };
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            repo::carddav::save_discovery(&tx, &config, &found.addressbooks, &[], found.is_own)?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();

    // A contact made here goes up, a phone sends one, and another client
    // makes one over JMAP.
    ctx.db
        .write(|conn| {
            let card = crate::carddav::vcard::Card::parse(ADA)?;
            let id = repo::contact_entries::store(conn, None, &card)?;
            assert!(repo::carddav::attach_new_contact(conn, 1, id)?);
            Ok(())
        })
        .await
        .unwrap();
    let sent = dav
        .request(
            "PUT",
            &grace_url,
            None,
            &[("If-None-Match", "*")],
            Some("text/vcard; charset=utf-8"),
            Some(GRACE.into()),
        )
        .await
        .unwrap();
    assert!(sent.ok(), "{sent:?}");
    let listed = contacts::address_books(&c).await.unwrap();
    let made = elsewhere(
        &c,
        "ContactCard/set",
        json!({"accountId": account, "create": {"katherine": {
            "@type": "Card", "version": "1.0",
            "uid": "urn:uuid:5f0c2a1e-9b8d-4e7f-a6c3-1d2e3f4a5b6c",
            "addressBookIds": {&listed.books[0].id: true},
            "name": {"isOrdered": true, "components": [
                {"kind": "given", "value": "Katherine"},
                {"kind": "surname", "value": "Johnson"}
            ]},
            "emails": {"e1": {
                "address": "katherine@nasa.example", "contexts": {"work": true}, "pref": 1
            }},
            "phones": {"p1": {
                "number": "+1 555 0199", "contexts": {"private": true},
                "features": {"voice": true}
            }},
            "organizations": {"o1": {"name": "NASA"}},
            "anniversaries": {"a1": {"kind": "birth", "date": {
                "@type": "PartialDate", "year": 1918, "month": 8, "day": 26
            }}}
        }}}),
    )
    .await;
    assert!(made["created"]["katherine"]["id"].is_string(), "{made}");
    assert!(
        crate::carddav::sync::sync_account(&ctx.db, &ctx.bus, &dav, 1)
            .await
            .unwrap()
    );
    // Each as the contacts screen shows it, but for the labels of its
    // addresses and numbers, which the server writes another way over JMAP.
    let shown_now = async |ctx: &SyncCtx| {
        let mut records = Vec::new();
        for name in ["Ada Lovelace", "Grace Hopper", "Katherine Johnson"] {
            let mut record = contact(ctx, name).await;
            assert_eq!(sync_state(&record), Synced, "{name}");
            let details = &mut record.details;
            for value in details.emails.iter_mut().chain(&mut details.phones) {
                value.label.clear();
            }
            records.push((record.id, shown(&record)));
        }
        assert_eq!(saved_contacts(ctx).await.len(), 3);
        records
    };
    let before = shown_now(&ctx).await;

    // JMAP leaves them to CardDAV until the switch, which disconnects
    // CardDAV and turns JMAP on, as Settings does.
    assert!(contacts::sync(&ctx, 1, &c).await);
    ctx.db
        .write(|conn| {
            let tx = conn.transaction()?;
            repo::carddav::disconnect(&tx, 1)?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    set_contacts_enabled(&ctx, true).await;
    assert!(contacts::sync(&ctx, 1, &c).await);
    assert_eq!(shown_now(&ctx).await, before);

    // An edit then goes up over JMAP and changes only what changed, also on
    // the phone's card.
    let grace = before[1].0;
    let card = card_of(&ctx, &c, grace).await.unwrap();
    edit_contact(&ctx, "Grace Hopper", |record| {
        for phone in &mut record.details.phones {
            if phone.value == "+1 555 0101" {
                phone.value = "+1 555 0102".into();
            }
        }
    })
    .await;
    assert!(contacts::sync(&ctx, 1, &c).await);
    let mut expected = before[1].1.clone();
    expected[2] = expected[2].replace("+1 555 0101", "+1 555 0102");
    assert_eq!(shown_now(&ctx).await[1].1, expected);
    let edited = card_of(&ctx, &c, grace).await.unwrap();
    let numbers = |card: &Value| {
        let mut numbers = card["phones"]
            .as_object()
            .unwrap()
            .values()
            .map(|phone| phone["number"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        numbers.sort();
        numbers
    };
    assert_eq!(numbers(&edited), ["+1 555 0100", "+1 555 0102"]);
    // Stalwart marks the name and addresses of a card ordered whenever it
    // saves it over JMAP, as it does for a patch of a phone number alone,
    // and Cyrus stamps the edit.
    fn unordered(value: &mut Value) {
        match value {
            Value::Object(object) => {
                object.remove("isOrdered");
                object.values_mut().for_each(unordered);
            }
            Value::Array(values) => values.iter_mut().for_each(unordered),
            _ => {}
        }
    }
    let rest = |card: &Value| {
        let mut card = card.clone();
        let members = card.as_object_mut().unwrap();
        members.remove("phones");
        members.remove("updated");
        unordered(&mut card);
        card
    };
    assert_eq!(rest(&edited), rest(&card));
}

fn push(changed: Value) -> jmap_client::event_source::Changes {
    match serde_json::from_value(json!({"@type": "StateChange", "changed": changed})).unwrap() {
        jmap_client::PushObject::StateChange { changed } => {
            jmap_client::event_source::Changes::new(None, changed)
        }
        _ => unreachable!(),
    }
}

/// An account that checks only when asked hears of none of its own changes,
/// yet one wake carries out all of a long queue.
#[tokio::test]
async fn a_long_queue_goes_out_without_waiting_for_another_check() {
    const QUEUED: usize = 45;
    let (_dir, ctx, _) = fixture().await;
    let unchanged = json!({
        "created": [], "updated": [], "destroyed": [], "hasMoreChanges": false
    });
    let mock = MockJmap {
        mailboxes: vec![mailbox("inbox-remote", "Inbox", Some("inbox"))],
        emails: (0..QUEUED)
            .map(|n| email(&format!("E{n}"), &format!("T{n}")))
            .collect(),
        changes: Some(unchanged.clone()),
        mailbox_changes: Some(unchanged),
        max_objects_in_get: 50,
        ..MockJmap::default()
    }
    .start()
    .await;
    persist_session(&ctx, 1, &mock.connected).await.unwrap();
    credentials::store_async(
        ctx.credentials.clone(),
        1,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    let mut config = ctx
        .db
        .read(|conn| Ok(repo::accounts::get_config(conn, 1)?.unwrap()))
        .await
        .unwrap();
    config.settings.mail_history = MailHistory::All;
    config.settings.check_interval = crate::models::CheckInterval::Manual;
    crate::db::testutil::store_settings(&ctx.db, &config).await;

    let (commands, rx) = mpsc::channel(4);
    let (_contacts, contacts_rx) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(config.settings.clone());
    let (synced, first_pass) = oneshot::channel();
    commands
        .try_send(SyncCmd::SyncNow {
            complete: Some(synced),
        })
        .unwrap();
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
    first_pass.await.unwrap().unwrap();

    let queued = ctx
        .db
        .write(|conn| {
            let messages = conn
                .prepare("SELECT id FROM messages WHERE jmap_id IS NOT NULL")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<i64>>>()?;
            for &id in &messages {
                repo::actions::enqueue(conn, 1, "star", Some(id), None, &json!({}), None)?;
            }
            Ok(messages.len())
        })
        .await
        .unwrap();
    assert_eq!(queued, QUEUED);
    commands.try_send(SyncCmd::RunActions).unwrap();

    let waiting = || {
        ctx.db.read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pending_actions WHERE state <> 'done'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        while waiting().await.unwrap() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the rest of the queue goes out");
    worker.abort();
    mock.task.abort();
}

#[tokio::test]
async fn a_jmap_account_is_back_soon_after_its_server() {
    let server = crate::sync::outage::Outage::start().await;
    let (_dir, ctx, mut config) = fixture().await;
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    config.jmap_url = format!("http://127.0.0.1:{}", server.port);
    config.settings.push = false;
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    let account_id = config.id;
    let (commands, rx) = mpsc::channel(8);
    let (_contacts, contacts_rx) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(config.settings.clone());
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
    server
        .passes(&ctx, account_id, || {
            commands.try_send(SyncCmd::RunActions).unwrap()
        })
        .await;
    worker.abort();
}

#[tokio::test]
async fn a_jmap_account_tries_once_the_network_is_back() {
    let server = crate::sync::outage::Outage::start().await;
    let (_dir, ctx, mut config) = fixture().await;
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();
    config.jmap_url = format!("http://127.0.0.1:{}", server.port);
    config.settings.push = false;
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    let (commands, rx) = mpsc::channel(8);
    let (_contacts, contacts_rx) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(config.settings.clone());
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
    server
        .is_tried_once_the_network_is_back(&ctx.db, || {
            commands.try_send(SyncCmd::NetworkBack).unwrap()
        })
        .await;
    worker.abort();
}

#[tokio::test(start_paused = true)]
async fn wakes_tell_whether_contacts_sync() {
    let (_dir, ctx, _) = fixture().await;
    let mut nudged = ctx.calendars.watch(1).await;
    let (commands, mut rx) = mpsc::channel(4);
    let (requests, contacts_rx) = mpsc::channel(4);
    let mut contacts = ContactRequests {
        rx: contacts_rx,
        waiting: Vec::new(),
    };
    let (settings_tx, mut settings) = watch::channel(crate::db::testutil::account_settings());
    let mut waiters = Vec::new();
    let deadline = tokio::time::sleep(Duration::from_secs(3600));
    tokio::pin!(deadline);
    let (hub, mut listener) = super::super::push::stand_in();
    // The worker of account "a" follows its mail, contacts and calendars,
    // and the calendars that "c" shares with it. "b" is another account of
    // the same sign-in, such as a shared mailbox, which has a worker of its
    // own.
    let interest = Interest {
        mail: Some("a".into()),
        contacts: Some("a".into()),
        calendars: vec!["a".into(), "c".into()],
    };
    let pass_started = tokio::time::Instant::now();
    let changed = |changed: Value| {
        hub.send(super::super::push::Heard::Changed(Arc::new(push(changed))))
            .unwrap();
    };
    // Calendar tasks are woken on tasks of their own, which run while the
    // test yields.
    macro_rules! wake {
        ($listener:expr) => {{
            let wake = next_wake(
                &mut rx,
                &mut contacts,
                &mut settings,
                &mut waiters,
                Pushes {
                    listener: $listener,
                    interest: &interest,
                    since: pass_started,
                },
                deadline.as_mut(),
                &ctx.calendars,
                1,
            )
            .await;
            tokio::task::yield_now().await;
            wake
        }};
    }
    // A push of contacts alone leaves mail be, one of both syncs both, and
    // one of mail leaves contacts be. Mail of the other account is for its
    // own worker.
    changed(json!({"a": {"ContactCard": "s1", "AddressBook": "s2"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Contacts);
    changed(json!({"a": {"ContactCard": "s3"}, "b": {"Email": "s4"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Contacts);
    changed(json!({"a": {"ContactCard": "s5", "Email": "s6"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: true });
    changed(json!({"a": {"Email": "s7", "Mailbox": "s8"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: false });
    assert!(nudged.try_recv().is_err());
    // One of the other account alone wakes nothing, not even the calendar
    // task.
    changed(json!({"b": {"Email": "s9", "ContactCard": "s10", "CalendarEvent": "s11"}}));
    changed(json!({"a": {"Email": "s12"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: false });
    assert!(nudged.try_recv().is_err());
    // One of calendars alone wakes their task and waits on, so the push of
    // calendars and mail after it is the one that wakes the worker.
    changed(json!({"a": {"CalendarEvent": "s13"}}));
    changed(json!({"a": {"Calendar": "s14", "Email": "s15"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: false });
    nudged.try_recv().unwrap();
    nudged.try_recv().unwrap_err();
    changed(json!({"a": {"CalendarEvent": "s15", "ContactCard": "s16"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Contacts);
    nudged.try_recv().unwrap();
    changed(json!({"c": {"CalendarEvent": "s17", "ContactCard": "s18", "Email": "s19"}}));
    changed(json!({"a": {"Email": "s20"}}));
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: false });
    nudged.try_recv().unwrap();
    // A connection opened before the pass began told of everything since.
    // One opened later may have left changes of all kinds untold, and so
    // may pushes the worker fell behind on.
    hub.send(super::super::push::Heard::Opened { at: pass_started })
        .unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    hub.send(super::super::push::Heard::Opened {
        at: tokio::time::Instant::now(),
    })
    .unwrap();
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: true });
    nudged.try_recv().unwrap();
    for state in 0..100 {
        changed(json!({"b": {"Email": format!("t{state}")}}));
    }
    assert_eq!(wake!(Some(&mut listener)), Wake::Sync { contacts: true });
    nudged.try_recv().unwrap();
    // A request for contacts is answered once they synced.
    let (done, answered) = oneshot::channel();
    requests.try_send(done).unwrap();
    assert_eq!(wake!(None), Wake::Contacts);
    contacts.answer();
    answered.await.unwrap();
    // A check asked for syncs contacts too, unlike queued actions or new
    // settings, and so does the interval's.
    commands
        .try_send(SyncCmd::SyncNow { complete: None })
        .unwrap();
    assert_eq!(wake!(None), Wake::Sync { contacts: true });
    commands.try_send(SyncCmd::RunActions).unwrap();
    assert_eq!(wake!(None), Wake::Sync { contacts: false });
    settings_tx.send_modify(|_| {});
    assert_eq!(wake!(None), Wake::Sync { contacts: false });
    assert_eq!(wake!(None), Wake::Sync { contacts: true });
    assert!(waiters.is_empty());
    assert!(nudged.try_recv().is_err());
}

/// Before the worker first connected, it doesn't know which account it
/// follows: mail of any wakes it, and contacts and calendars of none.
#[test]
fn a_worker_that_never_connected_follows_all_mail() {
    let unknown = Interest::default();
    let pushed = Pushed::of(
        &push(json!({"b": {"Email": "s1", "ContactCard": "s2", "CalendarEvent": "s3"}})),
        &unknown,
    );
    assert_eq!(
        pushed,
        Pushed {
            mail: true,
            contacts: false,
            calendars: false
        }
    );
    assert_eq!(pushed.wake(), Some(Wake::Sync { contacts: false }));
    let quiet = Pushed::of(&push(json!({})), &unknown);
    assert_eq!(quiet.wake(), None);
}

fn jmap_calendar(id: &str, name: &str, order: u64) -> Value {
    json!({
        "id": id, "name": name, "sortOrder": order, "isSubscribed": true,
        "isVisible": true, "isDefault": order == 1,
        "myRights": {"mayReadItems": true, "mayWriteAll": false, "mayDelete": false}
    })
}

fn calendar_event(id: &str, calendars: &[&str], title: &str) -> Value {
    json!({
        "@type": "Event", "id": id, "uid": format!("{id}@calendar.example"),
        "calendarIds": calendars
            .iter()
            .map(|calendar| ((*calendar).to_owned(), json!(true)))
            .collect::<serde_json::Map<_, _>>(),
        "isDraft": false, "isOrigin": true, "useDefaultAlerts": false,
        "title": title, "start": "2026-12-21T09:00:00", "timeZone": "Europe/Madrid",
        "duration": "PT1H"
    })
}

fn calendars_server(
    calendars: Vec<Value>,
    events: Vec<Value>,
) -> (MockJmap, Arc<std::sync::Mutex<MockCalendars>>) {
    let mut server = MockCalendars::default();
    for calendar in calendars {
        server.put_calendar(calendar);
    }
    for event in events {
        server.put_event(event);
    }
    let server = Arc::new(std::sync::Mutex::new(server));
    let mock = MockJmap {
        calendars: Some(server.clone()),
        max_objects_in_get: 500,
        ..MockJmap::default()
    };
    (mock, server)
}

/// A CalDAV connection of the account to `base_url`, signing in as
/// `username`.
async fn caldav_connection(ctx: &SyncCtx, base_url: &str, username: &str) -> i64 {
    let config = repo::caldav::ConnectionConfig {
        id: 0,
        account_id: 1,
        kind: crate::models::CalendarConnectionKind::Generic,
        base_url: base_url.to_owned(),
        username: username.to_owned(),
        principal_url: Some(format!("{base_url}principals/{username}/")),
        home_set_url: None,
        enabled: true,
        last_error: None,
    };
    ctx.calendar_db
        .write(move |conn| repo::caldav::insert_connection(conn, &config))
        .await
        .unwrap()
}

async fn jmap_connection(ctx: &SyncCtx) -> Option<repo::jmap_calendars::JmapConnection> {
    ctx.calendar_db
        .read(|conn| repo::jmap_calendars::of_account(conn, 1))
        .await
        .unwrap()
}

/// Has the account's calendars sync as the mock's server offers them, as a
/// pass of mail does. `known` is what the server said in the session.
async fn offer_calendars(
    ctx: &SyncCtx,
    mock: &Mock,
    known: &mut Option<super::super::calendars::Offer>,
) {
    super::super::calendars::offer(ctx, 1, &mock.connected, known).await;
}

/// Offers the calendars of the mock's server, as a pass of mail does, and
/// returns the account's calendar connection. The account's calendar task
/// is a stand-in, which syncs nothing.
async fn calendars_offered(ctx: &SyncCtx, mock: &Mock) -> i64 {
    let _nudges = ctx.calendars.watch(1).await;
    offer_calendars(ctx, mock, &mut None).await;
    jmap_connection(ctx).await.expect("calendars offered").id
}

async fn calendar_sync(ctx: &SyncCtx, mock: &Mock, connection: i64) -> crate::caldav::sync::Synced {
    super::super::calendars::sync(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &[],
        "me@test.dev",
    )
    .await
    .unwrap()
}

/// Syncs the calendars of `connection` with the changes made here that go
/// to them, as the account's calendar task routes them.
async fn calendar_upload(
    ctx: &SyncCtx,
    mock: &Mock,
    connection: i64,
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
    super::super::calendars::sync(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &pushes,
        "me@test.dev",
    )
    .await
    .unwrap()
}

/// A calendar the user may change every event of.
fn writable_calendar(id: &str, name: &str, order: u64) -> Value {
    let mut calendar = jmap_calendar(id, name, order);
    calendar["myRights"] = json!({
        "mayReadItems": true, "mayWriteAll": true, "mayWriteOwn": true,
        "mayUpdatePrivate": true, "mayRSVP": true, "mayDelete": true
    });
    calendar
}

/// The id of the event with this title here.
async fn event_id(ctx: &SyncCtx, title: &'static str) -> i64 {
    ctx.calendar_db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id FROM calendar_events WHERE summary = ?1",
                [title],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

async fn event_row(ctx: &SyncCtx, id: i64) -> repo::calendar::SyncRow {
    ctx.calendar_db
        .read(move |conn| Ok(repo::calendar::sync_row_for(conn, id)?.unwrap()))
        .await
        .unwrap()
}

/// Whether a change of the event `id` waits to go up.
async fn waits_to_go_up(ctx: &SyncCtx, id: i64) -> bool {
    ctx.calendar_db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT dirty = 1 OR deleted = 1 FROM calendar_events WHERE id = ?1",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// Renames the event with this title here, as the editor does.
async fn retitle(ctx: &SyncCtx, from: &'static str, to: &'static str) -> i64 {
    let id = event_id(ctx, from).await;
    ctx.calendar_db
        .write(move |conn| {
            let event = repo::calendar::get(conn, id)?.unwrap();
            let args = crate::models::UpdateEventArgs {
                event_id: id,
                summary: to.to_owned(),
                description: event.description.clone(),
                location: event.location.clone(),
                join_url: event.join_url.clone(),
                starts_at: event.starts_at,
                ends_at: event.ends_at,
                all_day: event.all_day,
                attendees: Vec::new(),
                notify: false,
                occurrence: None,
                series: false,
            };
            repo::calendar::update_local_fields(conn, &args, &event.attendees)
        })
        .await
        .unwrap();
    id
}

/// The events here, by title, whether they show in a calendar of a server,
/// and whether a change of them waits to go up.
async fn events_here(ctx: &SyncCtx) -> Vec<(String, bool, bool)> {
    ctx.calendar_db
        .read(|conn| {
            let events = conn
                .prepare(
                    "SELECT summary, calendar_id IS NOT NULL, dirty = 1 OR deleted = 1
                     FROM calendar_events ORDER BY summary",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(events)
        })
        .await
        .unwrap()
}

/// The conflicts with a copy the bus told of, as event ids and titles.
fn conflicts_told(
    events: &mut tokio::sync::broadcast::Receiver<crate::events::CoreEvent>,
) -> Vec<(i64, Option<String>)> {
    overruled(events)
        .into_iter()
        .filter_map(|(event, summary, kept)| kept.then_some((event, summary)))
        .collect()
}

/// The events the bus told lost a change against the server, as their ids and
/// titles, and whether the change stays in a copy.
fn overruled(
    events: &mut tokio::sync::broadcast::Receiver<crate::events::CoreEvent>,
) -> Vec<(i64, Option<String>, bool)> {
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let crate::events::CoreEvent::CalendarConflict {
            event_id,
            summary,
            kept,
        } = event
        {
            told.push((event_id, summary, kept));
        }
    }
    told
}

/// The events that show, by title, with the name of their calendar.
async fn shown_events(ctx: &SyncCtx) -> Vec<(String, String)> {
    ctx.calendar_db
        .read(|conn| {
            let shown = conn
                .prepare(
                    "SELECT e.summary, c.display_name FROM calendar_events e
                     JOIN calendars c ON c.id = e.calendar_id
                     WHERE e.deleted = 0 AND c.enabled = 1
                     ORDER BY e.summary, c.display_name",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(shown)
        })
        .await
        .unwrap()
}

fn showing(events: &[(&str, &str)]) -> Vec<(String, String)> {
    events
        .iter()
        .map(|(title, calendar)| ((*title).to_owned(), (*calendar).to_owned()))
        .collect()
}

/// The triggers of the alarms of the event with this title.
async fn alarm_triggers(ctx: &SyncCtx, title: &'static str) -> Vec<String> {
    let raw: String = ctx
        .calendar_db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT ical_raw FROM calendar_events WHERE summary = ?1",
                [title],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    raw.lines()
        .filter_map(|line| line.strip_prefix("TRIGGER:"))
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn jmap_calendars_sync_while_the_session_offers_them() {
    let (_dir, ctx, _config) = fixture().await;
    let mut nudges = ctx.calendars.watch(1).await;
    let mut events = ctx.bus.subscribe();
    // A server without calendars offers none, and neither does one of the
    // JSCalendar drafts before 2.0.
    let plain = MockJmap::default().start().await;
    let mut known = None;
    offer_calendars(&ctx, &plain, &mut known).await;
    assert_eq!(known, Some(None));
    let (server, calendars) = calendars_server(Vec::new(), Vec::new());
    calendars.lock().unwrap().no_version = true;
    let drafts = server.start().await;
    let mut known = None;
    offer_calendars(&ctx, &drafts, &mut known).await;
    assert_eq!(known, Some(None));
    assert!(jmap_connection(&ctx).await.is_none());
    assert!(nudges.try_recv().is_err() && events.try_recv().is_err());

    // One that offers them has them sync, and is asked once a session.
    let (server, _calendars) = calendars_server(Vec::new(), Vec::new());
    let mock = server.start().await;
    let mut known = None;
    offer_calendars(&ctx, &mock, &mut known).await;
    assert_eq!(known, Some(Some("mail-account".to_owned())));
    let connection = jmap_connection(&ctx).await.unwrap();
    assert!(connection.enabled);
    assert_eq!(connection.base_url, mock.connected.base_url);
    assert_eq!(connection.remote_account_id, "mail-account");
    nudges.try_recv().unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::CalendarUpdated { account_id: 1 })
    ));
    let requests = mock.calls("request").len();
    offer_calendars(&ctx, &mock, &mut known).await;
    assert_eq!(mock.calls("request").len(), requests);
    assert!(nudges.try_recv().is_err() && events.try_recv().is_err());

    // Ones that could not sign in try again once mail signed in, as they
    // sign in alike.
    let id = connection.id;
    ctx.calendar_db
        .write(move |conn| repo::caldav::set_connection_error(conn, id, Some("needs_reauth")))
        .await
        .unwrap();
    offer_calendars(&ctx, &mock, &mut known).await;
    nudges.try_recv().unwrap();
    assert!(events.try_recv().is_err());

    // A CalDAV server on the same site that signs in as someone else, such
    // as a team, syncs other calendars, which sync beside them.
    let caldav_at = format!("{}/dav/", mock.connected.base_url);
    let team = caldav_connection(&ctx, &caldav_at, "team@test.dev").await;
    offer_calendars(&ctx, &mock, &mut known).await;
    assert!(jmap_connection(&ctx).await.is_some());
    assert!(events.try_recv().is_err());
    // One that signs in as the user syncs them in their place, as every
    // event would show twice, until the user removes it or switches. What
    // the server offers stays noted for the switch.
    let caldav = caldav_connection(&ctx, &caldav_at, "ME@test.dev").await;
    offer_calendars(&ctx, &mock, &mut known).await;
    assert!(jmap_connection(&ctx).await.is_none());
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::CalendarUpdated { account_id: 1 })
    ));
    let base_url = mock.connected.base_url.clone();
    let standing_by = ctx
        .calendar_db
        .read(move |conn| repo::jmap_calendars::standing_by(conn, 1, &base_url, "mail-account"))
        .await
        .unwrap();
    assert!(standing_by);
    let requests = mock.calls("request").len();
    offer_calendars(&ctx, &mock, &mut known).await;
    assert_eq!(mock.calls("request").len(), requests);
    assert!(events.try_recv().is_err());
    for connection in [caldav, team] {
        ctx.calendar_db
            .write(move |conn| repo::caldav::remove_connection(conn, connection))
            .await
            .unwrap();
    }
    offer_calendars(&ctx, &mock, &mut known).await;
    assert!(jmap_connection(&ctx).await.is_some());

    // Paused by the user, they stay paused, and don't sign in again.
    let paused = jmap_connection(&ctx).await.unwrap().id;
    ctx.calendar_db
        .write(move |conn| {
            repo::caldav::set_connection_enabled(conn, paused, false)?;
            repo::caldav::set_connection_error(conn, paused, Some("needs_reauth"))
        })
        .await
        .unwrap();
    while nudges.try_recv().is_ok() {}
    offer_calendars(&ctx, &mock, &mut None).await;
    assert!(!jmap_connection(&ctx).await.unwrap().enabled);
    assert!(nudges.try_recv().is_err());

    // A server that no longer offers them has them go, and the note too.
    offer_calendars(&ctx, &plain, &mut None).await;
    assert!(jmap_connection(&ctx).await.is_none());
    let noted = ctx
        .calendar_db
        .read(|conn| repo::jmap_calendars::offer_of(conn, 1))
        .await
        .unwrap();
    assert_eq!(noted, None);
    for mock in [plain, drafts, mock] {
        mock.task.abort();
    }
}

/// The iCalendar a CalDAV server holds for the event `uid` titled `title`,
/// at the time of the mock's events.
fn caldav_copy(uid: &str, title: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTAMP:20261201T000000Z\r\nDTSTART;TZID=Europe/Madrid:20261221T090000\r\n\
         DTEND;TZID=Europe/Madrid:20261221T100000\r\nSUMMARY:{title}\r\nEND:VEVENT\r\n\
         END:VCALENDAR\r\n"
    )
}

/// Stores the CalDAV server's copy of the event `uid` in `calendar`, and
/// returns its row.
fn caldav_event(conn: &rusqlite::Connection, calendar: i64, uid: &str, title: &str) -> i64 {
    let ics = caldav_copy(uid, title);
    let main = crate::calendar::parse_ics(&ics).remove(0);
    let href = format!("/dav/{uid}.ics");
    repo::calendar::upsert_remote(conn, 1, calendar, &href, "\"1\"", &ics, &main).unwrap();
    conn.query_row(
        "SELECT id FROM calendar_events WHERE ical_uid = ?1",
        [uid],
        |row| row.get(0),
    )
    .unwrap()
}

#[tokio::test]
async fn calendars_switched_from_caldav_keep_their_events() {
    let (_dir, ctx, _config) = fixture().await;
    let writable = |id, name, order| {
        let mut calendar = jmap_calendar(id, name, order);
        calendar["myRights"]["mayWriteAll"] = json!(true);
        calendar
    };
    let (server, _calendars) = calendars_server(
        vec![writable("work", "Work", 1), writable("home", "Home", 2)],
        vec![
            calendar_event("e1", &["work"], "Standup"),
            calendar_event("e2", &["home"], "Dentist"),
            calendar_event("e3", &["work"], "Retro"),
            calendar_event("e4", &["work"], "Concert"),
        ],
    );
    let mock = server.start().await;
    // The user synced the same calendars over CalDAV, on the same site, and
    // a team's beside them.
    let caldav_at = format!("{}/dav/", mock.connected.base_url);
    let mine = caldav_connection(&ctx, &caldav_at, "me").await;
    let team = caldav_connection(&ctx, &caldav_at, "team@test.dev").await;
    let seeded = ctx
        .calendar_db
        .write(move |conn| {
            let config = |id| repo::caldav::get_connection(conn, id).map(Option::unwrap);
            let (mine, team) = (config(mine)?, config(team)?);
            let calendar = |connection, url: &str, name, color, shows| {
                repo::caldav::upsert_calendar_with_initial_enabled(
                    conn,
                    connection,
                    url,
                    Some(name),
                    color,
                    false,
                    shows,
                )
            };
            let work = calendar(&mine, "/dav/work/", "Work", None, true)?;
            repo::caldav::set_calendar_color(conn, work, "#112233", true)?;
            repo::caldav::set_calendar_in_view(conn, Some(work), false)?;
            // What the CalDAV server says of a color isn't the user's.
            let home = calendar(&mine, "/dav/home/", "Home", Some("#445566"), false)?;
            let shared = calendar(&team, "/dav/team/", "Team", None, true)?;
            repo::caldav::set_default_calendar(conn, 1, home)?;
            let standup = caldav_event(conn, work, "e1@calendar.example", "Standup");
            // Dismissed here, which the event keeps.
            conn.execute(
                "INSERT INTO calendar_reminders
                   (event_id, occurrence, account_id, due_at, ends_at, dismissed_at)
                 VALUES (?1, 0, 1, 10, 20, 15)",
                [standup],
            )?;
            // Moved here, which never reached the CalDAV server.
            let dentist = caldav_event(conn, home, "e2@calendar.example", "Dentist");
            let moved = caldav_copy("e2@calendar.example", "Dentist moved");
            repo::calendar::set_series_copy(conn, dentist, &moved, None)?;
            conn.execute(
                "UPDATE calendar_events SET dirty = 1, summary = 'Dentist moved' WHERE id = ?1",
                [dentist],
            )?;
            // So was one that a message brought to the server's calendar.
            let concert = caldav_event(conn, work, "e4@calendar.example", "Concert");
            let moved = caldav_copy("e4@calendar.example", "Concert moved");
            repo::calendar::set_series_copy(conn, concert, &moved, None)?;
            conn.execute(
                "UPDATE calendar_events SET dirty = 1, edited_fields = 1, message_id = 78,
                        summary = 'Concert moved' WHERE id = ?1",
                [concert],
            )?;
            // Gone from the server since the last CalDAV sync.
            caldav_event(conn, work, "gone@calendar.example", "Gone");
            // Made here, and never uploaded.
            let draft = caldav_event(conn, work, "draft@calendar.example", "Draft");
            conn.execute(
                "UPDATE calendar_events SET caldav_href = NULL, etag = NULL, dirty = 1, is_local = 1
                 WHERE id = ?1",
                [draft],
            )?;
            // Deleted here, which never reached the server.
            let deleted = caldav_event(conn, work, "e3@calendar.example", "Retro");
            conn.execute(
                "UPDATE calendar_events SET deleted = 1, dirty = 1 WHERE id = ?1",
                [deleted],
            )?;
            // Known from mail too.
            let invitation = caldav_event(conn, work, "invite@calendar.example", "Party");
            conn.execute(
                "UPDATE calendar_events SET message_id = 77 WHERE id = ?1",
                [invitation],
            )?;
            caldav_event(conn, shared, "team@calendar.example", "Team lunch");
            Ok((standup, dentist, concert, draft, invitation))
        })
        .await
        .unwrap();
    let (standup, dentist, concert, draft, invitation) = seeded;
    offer_calendars(&ctx, &mock, &mut None).await;
    assert!(jmap_connection(&ctx).await.is_none());

    let connection = ctx
        .calendar_db
        .write(move |conn| {
            let offer = repo::jmap_calendars::offer_of(conn, 1)?.unwrap();
            let logins = vec!["me".to_owned(), "me@test.dev".to_owned()];
            let switching: Vec<_> = repo::caldav::account_connections(conn, 1)?
                .into_iter()
                .filter(|connection| {
                    super::super::calendars::syncs_the_same(
                        conn,
                        connection,
                        &offer.base_url,
                        &logins,
                    )
                    .unwrap()
                })
                .collect();
            assert_eq!(
                switching
                    .iter()
                    .map(|connection| connection.id)
                    .collect::<Vec<_>>(),
                [mine]
            );
            let tx = conn.transaction()?;
            let connection = super::super::calendars::take_over(&tx, &offer, &switching)?;
            tx.commit()?;
            Ok(connection)
        })
        .await
        .unwrap();
    assert_eq!(jmap_connection(&ctx).await.unwrap().id, connection);
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(synced.new_events.is_empty());

    // The server's events are the same events here, which kept their ids,
    // and the calendars look as the user had them.
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[
            ("Concert", "Work"),
            ("Retro", "Work"),
            ("Standup", "Work"),
            ("Team lunch", "Team")
        ])
    );
    let rows = ctx
        .calendar_db
        .read(|conn| {
            let rows = conn
                .prepare(
                    "SELECT e.id, e.summary, c.display_name, e.is_local, e.message_id,
                            e.switched_to, e.dirty
                     FROM calendar_events e LEFT JOIN calendars c ON c.id = e.calendar_id
                     ORDER BY e.summary",
                )?
                .query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
        .unwrap();
    let row = |title: &str| {
        rows.iter()
            .find(|row| row.1 == title)
            .unwrap_or_else(|| panic!("{title} in {rows:?}"))
    };
    assert_eq!(row("Standup").0, standup);
    // One known from mail stays as mail brought it, the server not having it.
    assert_eq!(
        (row("Party").0, row("Party").2.as_deref(), row("Party").4),
        (invitation, None, Some(77))
    );
    // The edits that never went up stay beside the server's events, and the
    // deletion is undone, as the server has the event.
    for (title, id, calendar, message) in [
        ("Dentist", dentist, "Home", None),
        ("Concert", concert, "Work", Some(78)),
    ] {
        let event = row(title);
        assert_eq!(
            (event.0, event.2.as_deref(), event.4),
            (id, Some(calendar), message)
        );
        assert!(!event.6);
        let copy = row(&format!("{title} moved (conflict copy)"));
        assert_eq!((copy.2.as_deref(), copy.3, copy.4), (None, true, None));
    }
    assert_eq!(row("Retro").2.as_deref(), Some("Work"));
    // The event made here stays the user's own, and the one the server no
    // longer has goes.
    assert_eq!(
        (row("Draft").0, row("Draft").2.as_deref(), row("Draft").3),
        (draft, None, true)
    );
    assert!(rows.iter().all(|row| row.1 != "Gone" && row.5.is_none()));
    let calendars = ctx
        .calendar_db
        .read(|conn| repo::caldav::list_calendars(conn, Some(1)))
        .await
        .unwrap()
        .into_iter()
        .map(|calendar| {
            (
                calendar.display_name.unwrap(),
                calendar.connection_id,
                calendar.color,
                calendar.enabled,
                calendar.is_default,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calendars,
        [
            ("Home".to_owned(), connection, None, false, true),
            ("Team".to_owned(), team, None, true, false),
            (
                "Work".to_owned(),
                connection,
                Some("#112233".to_owned()),
                true,
                false
            ),
        ]
    );
    let hidden: Vec<String> = ctx
        .calendar_db
        .read(|conn| {
            let hidden = "SELECT c.display_name FROM calendars_out_of_view v
                          LEFT JOIN calendars c ON c.id = v.calendar_id";
            let hidden = conn
                .prepare(hidden)?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(hidden)
        })
        .await
        .unwrap();
    assert_eq!(hidden, ["Work"]);
    let left = ctx
        .calendar_db
        .read(|conn| repo::caldav::account_connections(conn, 1))
        .await
        .unwrap()
        .into_iter()
        .map(|connection| connection.id)
        .collect::<Vec<_>>();
    // The JMAP server first, as Settings lists an account's servers.
    assert_eq!(left, [connection, team]);
    // A pass of mail keeps them so, and its reminder stays dismissed.
    offer_calendars(&ctx, &mock, &mut None).await;
    assert_eq!(jmap_connection(&ctx).await.unwrap().id, connection);
    let dismissed = ctx
        .calendar_db
        .read(move |conn| repo::event_reminders::get(conn, standup, 0))
        .await
        .unwrap()
        .and_then(|state| state.dismissed_at);
    assert_eq!(dismissed, Some(15));
    mock.task.abort();
}

#[tokio::test]
async fn jmap_calendar_events_are_listed_then_follow_their_changes() {
    let (_dir, ctx, _config) = fixture().await;
    let mut theirs = jmap_calendar("theirs", "Theirs", 3);
    theirs["isSubscribed"] = json!(false);
    let (server, calendars) = calendars_server(
        vec![
            jmap_calendar("work", "Work", 1),
            jmap_calendar("home", "Home", 2),
            theirs,
        ],
        vec![
            calendar_event("e1", &["work"], "Standup"),
            calendar_event("e2", &["home"], "Dentist"),
            calendar_event("e3", &["theirs"], "Their party"),
            calendar_event("e4", &["work", "home"], "Review"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    let synced = calendar_sync(&ctx, &mock, connection).await;
    // What a listing finds isn't new. An event in two calendars shows once,
    // in the first, and those of a calendar the user didn't subscribe to
    // don't show.
    assert!(synced.changed && synced.new_events.is_empty());
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Dentist", "Home"), ("Review", "Work"), ("Standup", "Work")])
    );
    let shown_calendars = ctx
        .calendar_db
        .read(move |conn| repo::caldav::connection_calendars(conn, connection))
        .await
        .unwrap()
        .into_iter()
        .map(|calendar| (calendar.display_name.unwrap(), calendar.read_only))
        .collect::<Vec<_>>();
    assert_eq!(
        shown_calendars,
        [("Home".to_owned(), true), ("Work".to_owned(), true)]
    );

    // With nothing changed, one request tells so.
    let requests = mock.calls("request").len();
    assert!(!calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(mock.calls("request").len(), requests + 1);
    // Changes come in that request, and the events that came are told of.
    {
        let mut server = calendars.lock().unwrap();
        server.put_event(calendar_event("e1", &["work"], "Daily standup"));
        server.destroy_event("e2");
        server.put_event(calendar_event("e5", &["home"], "Plumber"));
    }
    let requests = mock.calls("request").len();
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(mock.calls("request").len(), requests + 1);
    assert!(synced.changed);
    let new = synced
        .new_events
        .iter()
        .map(|event| event.summary.as_deref());
    assert_eq!(new.collect::<Vec<_>>(), [Some("Plumber")]);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[
            ("Daily standup", "Work"),
            ("Plumber", "Home"),
            ("Review", "Work")
        ])
    );
    // A server that can't tell its changes any more has its events listed
    // again, and what went without a trace goes.
    {
        let mut server = calendars.lock().unwrap();
        server.events.retain(|event| event["id"] != "e5");
        server.event_log.push(("e5".to_owned(), Change::Destroyed));
        server.forgotten = server.event_log.len();
    }
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(synced.changed && synced.new_events.is_empty());
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Daily standup", "Work"), ("Review", "Work")])
    );
    assert_eq!(mock.calls("CalendarEvent/query").len(), 2);
    // Calendars were listed once, and came by their changes after.
    let gets = mock.calls("Calendar/get");
    let listings = gets
        .iter()
        .filter(|get| get.get("ids") == Some(&Value::Null));
    assert_eq!(listings.count(), 1);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_calendar_listings_start_over_when_events_come_or_go() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) = calendars_server(
        vec![jmap_calendar("work", "Work", 1)],
        (1..=5)
            .map(|n| calendar_event(&format!("e{n}"), &["work"], &format!("Meeting {n}")))
            .collect(),
    );
    server.max_objects_in_get = 2;
    {
        // Like Cyrus, every page is at position 0, and the state of events
        // moves on with no change to tell. Then an event goes.
        let mut calendars = calendars.lock().unwrap();
        calendars.position_zero = true;
        calendars.meanwhile.push_back(MockCalendars::drift);
        calendars
            .meanwhile
            .push_back(|server| server.destroy_event("e2"));
    }
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    // The state moving on alone left the listing be; the event going
    // started it over.
    let positions = mock
        .calls("CalendarEvent/query")
        .iter()
        .map(|query| query["position"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(positions, [0, 2, 4, 0, 2]);
    assert_eq!(mock.calls("CalendarEvent/changes").len(), 1);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[
            ("Meeting 1", "Work"),
            ("Meeting 3", "Work"),
            ("Meeting 4", "Work"),
            ("Meeting 5", "Work")
        ])
    );
    // The listing kept the state it began with, so the next sync follows on
    // from there.
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(!synced.changed);
    assert_eq!(mock.calls("CalendarEvent/query").len(), 5);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_calendar_pages_too_large_to_send_come_in_halves() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) = calendars_server(
        vec![jmap_calendar("work", "Work", 1)],
        (1..=7)
            .map(|n| calendar_event(&format!("e{n}"), &["work"], &format!("Meeting {n}")))
            .collect(),
    );
    server.max_objects_in_get = 8;
    calendars.lock().unwrap().most_events_in_get = Some(3);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(synced.changed);
    // The first page of eight and then of four were too large; the pages
    // after the one that worked keep its size.
    let pages = query_pages(&mock, "CalendarEvent/query");
    assert_eq!(pages, [(0, 8), (0, 4), (0, 2), (2, 2), (4, 2), (6, 2)]);
    assert_eq!(shown_events(&ctx).await.len(), 7);
    // The listing finished, so the next sync asks for the changes only.
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(!synced.changed);
    assert_eq!(mock.calls("CalendarEvent/query").len(), pages.len());
    mock.task.abort();
}

/// The (position, limit) of each CalendarEvent/query or ContactCard/query.
fn query_pages(mock: &Mock, method: &str) -> Vec<(u64, u64)> {
    mock.calls(method)
        .iter()
        .map(|query| {
            let at = |name: &str| query[name].as_u64().unwrap();
            (at("position"), at("limit"))
        })
        .collect()
}

/// The maxChanges of each call of `method`.
fn most_changes(mock: &Mock, method: &str) -> Vec<u64> {
    mock.calls(method)
        .iter()
        .map(|changes| changes["maxChanges"].as_u64().unwrap())
        .collect()
}

#[tokio::test]
async fn a_jmap_calendar_event_too_large_to_send_alone_fails_the_sync() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) = calendars_server(
        vec![jmap_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Meeting")],
    );
    server.max_objects_in_get = 8;
    calendars.lock().unwrap().most_events_in_get = Some(0);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    let place = mock.place();
    let sync = || {
        super::super::calendars::sync(
            &ctx.calendar_db,
            &ctx.bus,
            &place,
            connection,
            &[],
            "me@test.dev",
        )
    };
    // Smaller pages end at one event, which is the sync's error.
    let error = sync().await.unwrap_err();
    assert!(error.to_string().contains("requestTooLarge"), "{error}");
    assert_eq!(
        query_pages(&mock, "CalendarEvent/query"),
        [(0, 8), (0, 4), (0, 2), (0, 1)]
    );
    // No state was kept, so the next sync lists the events again.
    let connection_state = ctx
        .calendar_db
        .read(move |conn| repo::jmap_calendars::of_account(conn, 1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(connection_state.event_state, None);
    sync().await.unwrap_err();
    assert_eq!(mock.calls("CalendarEvent/query").len(), 8);
    assert!(shown_events(&ctx).await.is_empty());
    mock.task.abort();
}

#[tokio::test]
async fn smaller_jmap_calendar_pages_last_through_a_listing_that_starts_over() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) = calendars_server(
        vec![jmap_calendar("work", "Work", 1)],
        (1..=9)
            .map(|n| calendar_event(&format!("e{n}"), &["work"], &format!("Meeting {n}")))
            .collect(),
    );
    server.max_objects_in_get = 4;
    {
        // The second page is too large, and an event goes while the
        // smaller one is asked for.
        let mut calendars = calendars.lock().unwrap();
        calendars
            .meanwhile
            .push_back(|server| server.most_events_in_get = Some(2));
        calendars
            .meanwhile
            .push_back(|server| server.destroy_event("e1"));
    }
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        query_pages(&mock, "CalendarEvent/query"),
        [(0, 4), (4, 4), (4, 2), (0, 2), (2, 2), (4, 2), (6, 2)]
    );
    assert_eq!(shown_events(&ctx).await.len(), 8);
    mock.task.abort();
}

/// Events that only change leave a listing as it is, however small its pages
/// became: whether some came or went is asked for as many as ever.
#[tokio::test]
async fn smaller_jmap_calendar_pages_dont_start_a_listing_over_for_mere_changes() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) = calendars_server(
        vec![jmap_calendar("work", "Work", 1)],
        (1..=7)
            .map(|n| calendar_event(&format!("e{n}"), &["work"], &format!("Meeting {n}")))
            .collect(),
    );
    server.max_objects_in_get = 4;
    {
        // The second page is too large, and three events change while the
        // smaller one is asked for, which is too large as well.
        let mut calendars = calendars.lock().unwrap();
        calendars
            .meanwhile
            .push_back(|server| server.most_events_in_get = Some(1));
        calendars.meanwhile.push_back(|server| {
            for id in ["e1", "e2", "e3"] {
                server.put_event(calendar_event(id, &["work"], "Moved"));
            }
        });
    }
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        query_pages(&mock, "CalendarEvent/query"),
        [(0, 4), (4, 4), (4, 2), (4, 1), (5, 1), (6, 1)]
    );
    assert_eq!(most_changes(&mock, "CalendarEvent/changes"), [4]);
    assert_eq!(shown_events(&ctx).await.len(), 7);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_calendar_changes_too_large_to_send_come_in_smaller_parts() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) = calendars_server(
        vec![jmap_calendar("work", "Work", 1)],
        vec![
            calendar_event("e1", &["work"], "Meeting 1"),
            calendar_event("e2", &["work"], "Meeting 2"),
        ],
    );
    server.max_objects_in_get = 8;
    calendars.lock().unwrap().most_events_in_get = Some(3);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    // Five events come at once, as from an import elsewhere.
    {
        let mut server = calendars.lock().unwrap();
        for n in 3..=7 {
            server.put_event(calendar_event(
                &format!("e{n}"),
                &["work"],
                &format!("Meeting {n}"),
            ));
        }
    }
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(synced.new_events.len(), 5);
    assert_eq!(shown_events(&ctx).await.len(), 7);
    // Eight and four changes were too many to get; the pages after keep to
    // two.
    assert_eq!(
        most_changes(&mock, "CalendarEvent/changes"),
        [8, 4, 2, 2, 2]
    );
    // The state moved on, so the next sync has nothing to get.
    assert!(!calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(mock.calls("CalendarEvent/query").len(), 1);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_calendar_events_show_while_their_calendars_do() {
    let (_dir, ctx, _config) = fixture().await;
    let mut theirs = jmap_calendar("theirs", "Theirs", 3);
    theirs["isSubscribed"] = json!(false);
    let (server, calendars) = calendars_server(
        vec![
            jmap_calendar("work", "Work", 1),
            jmap_calendar("home", "Home", 2),
            theirs.clone(),
        ],
        vec![
            calendar_event("e1", &["work"], "Standup"),
            calendar_event("e3", &["theirs"], "Their party"),
            calendar_event("e4", &["work", "home"], "Review"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Review", "Work"), ("Standup", "Work")])
    );
    // Subscribed to on another device, a calendar has its events listed,
    // as no change of events tells of them.
    theirs["isSubscribed"] = json!(true);
    calendars.lock().unwrap().put_calendar(theirs);
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(synced.changed && synced.new_events.is_empty());
    assert_eq!(mock.calls("CalendarEvent/query").len(), 2);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[
            ("Review", "Work"),
            ("Standup", "Work"),
            ("Their party", "Theirs")
        ])
    );
    // Unsubscribed, a calendar's events go, but for those in another one,
    // which show there.
    let mut work = jmap_calendar("work", "Work", 1);
    work["isSubscribed"] = json!(false);
    calendars.lock().unwrap().put_calendar(work);
    assert!(calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Review", "Home"), ("Their party", "Theirs")])
    );
    // Hidden on another device, a calendar's events stay but don't show.
    let mut home = jmap_calendar("home", "Home", 2);
    home["isVisible"] = json!(false);
    calendars.lock().unwrap().put_calendar(home);
    assert!(calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Their party", "Theirs")])
    );
    assert_eq!(mock.calls("CalendarEvent/query").len(), 2);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_events_take_the_alerts_their_calendars_give() {
    let (_dir, ctx, _config) = fixture().await;
    let alerts = |offset: &str| json!({"k1": {"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": offset}}});
    let mut work = jmap_calendar("work", "Work", 1);
    work["defaultAlertsWithTime"] = alerts("-PT10M");
    let mut standup = calendar_event("e1", &["work"], "Standup");
    standup["useDefaultAlerts"] = json!(true);
    let (server, calendars) = calendars_server(
        vec![work.clone()],
        vec![standup, calendar_event("e2", &["work"], "Lunch")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(alarm_triggers(&ctx, "Standup").await, ["-PT10M"]);
    assert!(alarm_triggers(&ctx, "Lunch").await.is_empty());
    // Changed on their calendar, they change on its events, which didn't.
    work["defaultAlertsWithTime"] = alerts("-PT30M");
    calendars.lock().unwrap().put_calendar(work);
    let synced = calendar_sync(&ctx, &mock, connection).await;
    assert!(synced.changed && synced.new_events.is_empty());
    assert_eq!(alarm_triggers(&ctx, "Standup").await, ["-PT30M"]);
    assert!(alarm_triggers(&ctx, "Lunch").await.is_empty());
    assert_eq!(mock.calls("CalendarEvent/query").len(), 1);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_events_made_here_go_up_and_come_back_as_the_server_keeps_them() {
    let (_dir, ctx, _config) = fixture().await;
    let mut own_only = jmap_calendar("team", "Team", 3);
    own_only["myRights"]["mayWriteOwn"] = json!(true);
    let (server, calendars) = calendars_server(
        vec![
            writable_calendar("work", "Work", 1),
            writable_calendar("home", "Home", 2),
            own_only,
            jmap_calendar("holidays", "Holidays", 4),
        ],
        Vec::new(),
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    // The user may write a calendar where they may change every event or
    // their own, and new events go to the server's default.
    let (rights, default) = ctx
        .calendar_db
        .read(move |conn| {
            let mut rights = repo::caldav::connection_calendars(conn, connection)?
                .into_iter()
                .map(|calendar| (calendar.url, calendar.read_only))
                .collect::<Vec<_>>();
            rights.sort();
            let default = repo::caldav::default_calendar(conn, 1)?;
            Ok((rights, default.map(|calendar| calendar.url)))
        })
        .await
        .unwrap();
    assert_eq!(
        rights,
        [
            ("holidays".to_owned(), true),
            ("home".to_owned(), false),
            ("team".to_owned(), false),
            ("work".to_owned(), false)
        ]
    );
    assert_eq!(default.as_deref(), Some("work"));

    // A new event, made as the app makes one.
    let id = ctx
        .calendar_db
        .write(|conn| {
            let work = repo::caldav::default_calendar(conn, 1)?.unwrap();
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(work.id),
                "planning@this.device",
                "Planning",
                Some("Room 4"),
                None,
                None,
                None,
                "me@test.dev",
                &[],
                1_797_840_000_000,
                1_797_843_600_000,
                false,
            )?;
            repo::calendar::mark_dirty(conn, id)?;
            Ok(id)
        })
        .await
        .unwrap();
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(synced.changed);
    assert_eq!(synced.calendar_error, None);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    // A new event can't overwrite anything, so it goes in any state, and
    // the server tells no one of it.
    assert_eq!(sets[0].get("ifInState"), None);
    assert_eq!(sets[0]["sendSchedulingMessages"], json!(false));
    let created = &sets[0]["create"][format!("n{id}")];
    assert_eq!(created["@type"], "Event");
    assert_eq!(created["version"], "2.0");
    assert_eq!(created["uid"], "planning@this.device");
    assert_eq!(created["title"], "Planning");
    assert_eq!(created["calendarIds"], json!({"work": true}));
    for member in ["id", "isOrigin", "sequence", "updated", "method"] {
        assert_eq!(created.get(member), None, "{member}");
    }
    // It is the server's event now, read back as the server keeps it.
    let row = event_row(&ctx, id).await;
    assert_eq!(row.caldav_href.as_deref(), Some("new1"));
    assert!(!waits_to_go_up(&ctx, id).await);
    assert_eq!(row.event.location.as_deref(), Some("Room 4"));
    assert_eq!(shown_events(&ctx).await, showing(&[("Planning", "Work")]));
    let stored = jmap_connection(&ctx).await.unwrap().event_state;
    assert_eq!(
        stored,
        Some(logged_state(calendars.lock().unwrap().event_log.len()))
    );
    // Nothing goes up again.
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(!synced.changed);
    assert_eq!(mock.calls("CalendarEvent/set").len(), 1);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_event_edits_go_up_as_what_they_change() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = retitle(&ctx, "Standup", "Daily standup").await;
    // Meanwhile another device gave it a place.
    let mut placed = calendar_event("e1", &["work"], "Standup");
    placed["locations"] = json!({"l1": {"@type": "Location", "name": "Room 1"}});
    calendars.lock().unwrap().put_event(placed);
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(synced.changed);
    assert_eq!(synced.calendar_error, None);
    // Only what changed here goes up, while the events are as they synced.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["update"], json!({"e1": {"title": "Daily standup"}}));
    assert!(sets[0]["ifInState"].is_string());
    let kept = calendars.lock().unwrap().events[0].clone();
    assert_eq!(kept["title"], "Daily standup");
    assert_eq!(kept["locations"]["l1"]["name"], "Room 1");
    // The copy here reads both.
    assert!(!waits_to_go_up(&ctx, id).await);
    let row = event_row(&ctx, id).await;
    assert_eq!(row.event.summary.as_deref(), Some("Daily standup"));
    assert_eq!(row.event.location.as_deref(), Some("Room 1"));
    mock.task.abort();
}

#[tokio::test]
async fn jmap_edits_of_what_changed_there_too_stay_as_a_copy() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let mut events = ctx.bus.subscribe();
    let id = retitle(&ctx, "Standup", "Daily standup").await;
    calendars
        .lock()
        .unwrap()
        .put_event(calendar_event("e1", &["work"], "Team standup"));
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(synced.changed);
    assert_eq!(synced.calendar_error, None);
    // The server's copy wins, and the edit stays as an event of this
    // device, as with CalDAV.
    assert!(mock.calls("CalendarEvent/set").is_empty());
    assert_eq!(
        events_here(&ctx).await,
        [
            ("Daily standup (conflict copy)".to_owned(), false, false),
            ("Team standup".to_owned(), true, false)
        ]
    );
    assert_eq!(
        conflicts_told(&mut events),
        [(id, Some("Daily standup".to_owned()))]
    );
    mock.task.abort();
}

#[tokio::test]
async fn jmap_meetings_someone_else_organizes_keep_an_edit_apart() {
    let (_dir, ctx, _config) = fixture().await;
    let mut review = calendar_event("e1", &["work"], "Review");
    review["isOrigin"] = json!(false);
    review["organizerCalendarAddress"] = json!("mailto:boss@calendar.example");
    review["participants"] = json!({
        "p1": {
            "@type": "Participant", "calendarAddress": "mailto:boss@calendar.example",
            "roles": {"owner": true, "attendee": true}
        },
        "p2": {
            "@type": "Participant", "calendarAddress": "mailto:me@test.dev",
            "roles": {"attendee": true}, "participationStatus": "accepted"
        }
    });
    let (server, _calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], vec![review]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    retitle(&ctx, "Review", "My review").await;
    calendar_upload(&ctx, &mock, connection).await;
    // Only the organizer changes it (draft section 5.9), so the edit
    // stays apart, as if the server had changed the meeting meanwhile.
    assert!(mock.calls("CalendarEvent/set").is_empty());
    assert_eq!(
        events_here(&ctx).await,
        [
            ("My review (conflict copy)".to_owned(), false, false),
            ("Review".to_owned(), true, false)
        ]
    );
    mock.task.abort();
}

#[tokio::test]
async fn jmap_deletions_go_unless_the_event_changed_there() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![
            calendar_event("e1", &["work"], "Standup"),
            calendar_event("e2", &["work"], "Lunch"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (standup, lunch) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
    );
    ctx.calendar_db
        .write(move |conn| {
            repo::calendar::mark_deleted(conn, standup)?;
            repo::calendar::mark_deleted(conn, lunch)
        })
        .await
        .unwrap();
    calendars
        .lock()
        .unwrap()
        .put_event(calendar_event("e2", &["work"], "Team lunch"));
    let mut told = ctx.bus.subscribe();
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(synced.changed);
    assert_eq!(
        overruled(&mut told),
        [(lunch, Some("Lunch".to_owned()), false)]
    );
    assert_eq!(synced.calendar_error, None);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["destroy"], json!(["e1"]));
    assert!(sets[0]["ifInState"].is_string());
    // One changed on the server since stays, as the server has it, as a
    // CalDAV server refuses to delete it.
    let left = calendars
        .lock()
        .unwrap()
        .events
        .iter()
        .map(|event| event["id"].clone())
        .collect::<Vec<_>>();
    assert_eq!(left, [json!("e2")]);
    assert_eq!(
        events_here(&ctx).await,
        [("Team lunch".to_owned(), true, false)]
    );
    mock.task.abort();
}

/// A series is deleted for good although its copy here held what its server
/// doesn't have, such as a date whose change was refused (#2183). One that
/// did change there still comes back.
#[tokio::test]
async fn jmap_series_whose_copy_here_differs_are_deleted_for_good() {
    const SECOND: i64 = 1_798_444_800_000;
    #[derive(Clone, Copy, Debug)]
    enum Here {
        DateChanged,
        DateDeleted,
        DateAnswered,
        Answered,
    }
    for here in [
        Here::DateChanged,
        Here::DateDeleted,
        Here::DateAnswered,
        Here::Answered,
    ] {
        for changed_there in [false, true] {
            let case = format!("{here:?}, changed there: {changed_there}");
            let (_dir, ctx, _config) = fixture().await;
            let mut weekly = invitation("e1", "Standup");
            weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
            let (server, calendars) = calendars_server(
                vec![writable_calendar("work", "Work", 1)],
                vec![weekly.clone()],
            );
            let mock = server.start().await;
            let connection = calendars_offered(&ctx, &mock).await;
            calendar_sync(&ctx, &mock, connection).await;
            let id = event_id(&ctx, "Standup").await;
            let before = event_row(&ctx, id).await.ical_raw.unwrap();
            match here {
                Here::DateChanged | Here::DateDeleted => {
                    let title = matches!(here, Here::DateChanged).then_some("Outside");
                    let date = change_dates(&ctx, id, &[(SECOND, title)]).await.remove(0);
                    let copy = date.applied(&before, "e1@calendar.example", false);
                    let copy = copy.unwrap_or_else(|| panic!("{case} {before}"));
                    written_here(&ctx, id, copy).await;
                    dates_failed(&ctx, id).await;
                }
                Here::DateAnswered | Here::Answered => {
                    let copy = match here {
                        Here::Answered => {
                            crate::calendar::with_partstat(&before, "me@test.dev", "ACCEPTED")
                        }
                        _ => crate::calendar::with_occurrence_partstat(
                            &before,
                            SECOND,
                            "me@test.dev",
                            "DECLINED",
                            1,
                        ),
                    };
                    written_here(&ctx, id, copy.unwrap()).await;
                }
            }
            assert_ne!(event_row(&ctx, id).await.ical_raw.unwrap(), before);
            delete_here(&ctx, id, false).await;
            if changed_there {
                weekly["title"] = json!("Retro");
                calendars.lock().unwrap().put_event(weekly);
            }
            let mut told = ctx.bus.subscribe();
            let synced = calendar_upload(&ctx, &mock, connection).await;
            assert_eq!(synced.calendar_error, None, "{case}");
            let there = calendars.lock().unwrap().events.len();
            let told = overruled(&mut told);
            let shown = events_here(&ctx).await;
            if changed_there {
                assert_eq!(there, 1, "{case}");
                // So does the date that was deleted, and the change of one
                // stays in a copy.
                let date = matches!(here, Here::DateChanged | Here::DateDeleted);
                let kept = usize::from(matches!(here, Here::DateChanged));
                let back = (id, Some("Standup".to_owned()), false);
                assert_eq!(told.first(), Some(&back), "{case} {told:?}");
                assert_eq!(told.len(), 1 + usize::from(date), "{case} {told:?}");
                let retro = ("Retro".to_owned(), true, false);
                assert!(shown.contains(&retro), "{case} {shown:?}");
                assert_eq!(shown.len(), 1 + kept, "{case} {shown:?}");
            } else {
                assert_eq!(there, 0, "{case}");
                assert!(told.is_empty(), "{case} {told:?}");
                assert!(shown.is_empty(), "{case} {shown:?}");
            }
            mock.task.abort();
        }
    }
}

/// A series is deleted while the change of one of its dates, or the answer
/// to one, is on its way. What its server then has is no change of someone
/// else's.
#[tokio::test]
async fn jmap_series_deleted_while_a_date_goes_up_are_deleted_for_good() {
    use crate::caldav::task::QueuedAnswer;
    const SECOND: i64 = 1_798_444_800_000;
    const SET: &str = "CalendarEvent/set";
    for answers in [false, true] {
        let (_dir, ctx, _config) = fixture().await;
        let mut weekly = invitation("e1", "Standup");
        weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        if !answers {
            weekly = calendar_event("e1", &["work"], "Standup");
            weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        }
        let (server, calendars) =
            calendars_server(vec![writable_calendar("work", "Work", 1)], vec![weekly]);
        let holds = server.holds.clone();
        let mock = server.start().await;
        let connection = calendars_offered(&ctx, &mock).await;
        calendar_sync(&ctx, &mock, connection).await;
        let id = event_id(&ctx, "Standup").await;
        *holds.lock().unwrap() = Some(SET);
        let goes_up = async {
            if answers {
                let queued = QueuedAnswer {
                    event_id: id,
                    partstat: "DECLINED".into(),
                    attendee: "me@test.dev".into(),
                    comment: None,
                    notify: true,
                    meeting: None,
                    calendar_id: None,
                    occurrence: Some(SECOND),
                    schedule: true,
                    absent: false,
                    mailed: false,
                };
                answer_queued(&ctx, id, &queued, "inflight").await;
                let row = event_row(&ctx, id).await;
                super::super::calendars::answer(
                    &ctx.calendar_db,
                    &ctx.bus,
                    &mock.place(),
                    connection,
                    &row,
                    &queued,
                )
                .await
                .unwrap();
            } else {
                let dates = change_dates(&ctx, id, &[(SECOND, Some("Outside"))]).await;
                assert_eq!(send_dates(&ctx, &mock, connection, &dates).await, [true]);
                dates_done(&ctx, id).await;
            }
        };
        let deleted = async {
            while mock.calls(SET).is_empty() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            delete_here(&ctx, id, false).await;
            *holds.lock().unwrap() = None;
        };
        tokio::join!(goes_up, deleted);
        let there = calendars.lock().unwrap().events.clone();
        let date = &there[0]["recurrenceOverrides"]["2026-12-28T09:00:00"];
        assert!(date.is_object(), "it went up, answers: {answers} {there:?}");
        let mut told = ctx.bus.subscribe();
        calendar_upload(&ctx, &mock, connection).await;
        let told = overruled(&mut told);
        assert!(told.is_empty(), "answers: {answers} {told:?}");
        let left = calendars.lock().unwrap().events.clone();
        assert!(left.is_empty(), "answers: {answers} {left:?}");
        assert!(events_here(&ctx).await.is_empty(), "answers: {answers}");
        mock.task.abort();
    }
}

/// Queues an answer to the event `id`, now in `state`, and writes it into the
/// copy here, as the app does.
async fn answer_queued(
    ctx: &SyncCtx,
    id: i64,
    queued: &crate::caldav::task::QueuedAnswer,
    state: &'static str,
) {
    let raw = event_row(ctx, id).await.ical_raw.unwrap();
    let (attendee, partstat) = (queued.attendee.as_str(), queued.partstat.as_str());
    let copy = match queued.occurrence {
        Some(date) => crate::calendar::with_occurrence_partstat(&raw, date, attendee, partstat, 1),
        None => crate::calendar::with_partstat(&raw, attendee, partstat),
    };
    let payload = serde_json::to_value(queued).unwrap();
    ctx.calendar_db
        .write(move |conn| {
            repo::calendar::set_ical_raw(conn, id, &copy.unwrap())?;
            let kind = crate::caldav::task::ANSWER_KIND;
            let action = repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
            repo::actions::set_state(conn, action, state, None)
        })
        .await
        .unwrap();
}

/// The server takes an answer and its response is lost, as the connection
/// drops or the app is closed, and then the event is deleted. What the server
/// has of it is the user's own, so the event comes back only when someone
/// changed it there.
#[tokio::test]
async fn jmap_events_deleted_after_an_answer_whose_response_was_lost_stay_deleted() {
    use crate::caldav::task::QueuedAnswer;
    const SET: &str = "CalendarEvent/set";
    // The next cycle ends the answer before the deletion goes up. An app that
    // was closed finds it in flight, and a newer one may have taken its place.
    for state in ["done", "inflight", "pending", "cancelled", "failed"] {
        for occurrence in [None, Some(1_798_444_800_000)] {
            for changed_there in [false, true] {
                let case = format!("{state} {occurrence:?}, changed there: {changed_there}");
                let (_dir, ctx, _config) = fixture().await;
                let mut weekly = invitation("e1", "Standup");
                weekly["recurrenceRule"] =
                    json!({"@type": "RecurrenceRule", "frequency": "weekly"});
                let (server, calendars) =
                    calendars_server(vec![writable_calendar("work", "Work", 1)], vec![weekly]);
                let loses = server.loses.clone();
                let mock = server.start().await;
                let connection = calendars_offered(&ctx, &mock).await;
                calendar_sync(&ctx, &mock, connection).await;
                let id = event_id(&ctx, "Standup").await;
                let queued = QueuedAnswer {
                    event_id: id,
                    partstat: "DECLINED".into(),
                    attendee: "me@test.dev".into(),
                    comment: None,
                    notify: true,
                    meeting: None,
                    calendar_id: None,
                    occurrence,
                    schedule: true,
                    absent: false,
                    mailed: false,
                };
                answer_queued(&ctx, id, &queued, state).await;
                *loses.lock().unwrap() = Some(SET);
                let before = calendars.lock().unwrap().events.clone();
                let answered = super::super::calendars::answer(
                    &ctx.calendar_db,
                    &ctx.bus,
                    &mock.place(),
                    connection,
                    &event_row(&ctx, id).await,
                    &queued,
                )
                .await;
                assert!(answered.is_err(), "{case} {answered:?}");
                let mut there = calendars.lock().unwrap().events.clone();
                assert_ne!(there, before, "{case}");
                delete_here(&ctx, id, false).await;
                if changed_there {
                    there[0]["title"] = json!("Retro");
                    calendars.lock().unwrap().put_event(there.remove(0));
                }
                let mut told = ctx.bus.subscribe();
                calendar_upload(&ctx, &mock, connection).await;
                let (told, shown) = (overruled(&mut told), events_here(&ctx).await);
                let left = calendars.lock().unwrap().events.len();
                if changed_there {
                    assert_eq!(left, 1, "{case}");
                    assert_eq!(told, [(id, Some("Standup".to_owned()), false)], "{case}");
                    assert_eq!(shown, [("Retro".to_owned(), true, false)], "{case}");
                } else {
                    assert_eq!(left, 0, "{case} {told:?}");
                    assert!(
                        told.is_empty() && shown.is_empty(),
                        "{case} {told:?} {shown:?}"
                    );
                }
                mock.task.abort();
            }
        }
    }
}

/// An import whose undo is on its way, as the file is imported again.
#[tokio::test]
async fn jmap_events_brought_back_while_they_are_deleted_go_up_anew() {
    static CALENDAR: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let (dir, ctx, _config) = fixture().await;
    CALENDAR.set(dir.path().join("calendar.db")).unwrap();
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = event_id(&ctx, "Standup").await;
    ctx.calendar_db
        .write(move |conn| {
            // An imported event is the user's own.
            conn.execute(
                "UPDATE calendar_events SET is_local = 1 WHERE id = ?1",
                [id],
            )?;
            repo::calendar::mark_deleted(conn, id)
        })
        .await
        .unwrap();
    calendars.lock().unwrap().before_set = Some(|_| {
        rusqlite::Connection::open(CALENDAR.get().unwrap())
            .unwrap()
            .execute(
                "UPDATE calendar_events SET deleted = 0, dirty = 1, status = NULL",
                [],
            )
            .unwrap();
    });
    calendar_upload(&ctx, &mock, connection).await;
    assert!(waits_to_go_up(&ctx, id).await);
    calendar_upload(&ctx, &mock, connection).await;
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0]["destroy"], json!(["e1"]));
    assert_eq!(sets[1]["create"][format!("n{id}")]["title"], "Standup");
    assert_eq!(
        events_here(&ctx).await,
        [("Standup".to_owned(), true, false)]
    );
    mock.task.abort();
}

#[tokio::test]
async fn jmap_edits_of_events_gone_from_the_server_go_up_anew() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = retitle(&ctx, "Standup", "Daily standup").await;
    calendars.lock().unwrap().destroy_event("e1");
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    // The edit made here wins, as it does over CalDAV.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    let created = &sets[0]["create"][format!("n{id}")];
    assert_eq!(created["uid"], "e1@calendar.example");
    assert_eq!(created["title"], "Daily standup");
    assert_eq!(
        event_row(&ctx, id).await.caldav_href.as_deref(),
        Some("new1")
    );
    assert!(!waits_to_go_up(&ctx, id).await);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_edits_after_new_events_wait_for_changes_made_between() {
    let (_dir, ctx, _config) = fixture().await;
    let (mut server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    // Each change goes in a call of its own.
    server.max_objects_in_set = Some(1);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    // A new event made here, and then an edit of one that came later.
    let planning = ctx
        .calendar_db
        .write(|conn| {
            let work = repo::caldav::default_calendar(conn, 1)?.unwrap();
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(work.id),
                "planning@this.device",
                "Planning",
                None,
                None,
                None,
                None,
                "me@test.dev",
                &[],
                1_797_840_000_000,
                1_797_843_600_000,
                false,
            )?;
            repo::calendar::mark_dirty(conn, id)?;
            Ok(id)
        })
        .await
        .unwrap();
    calendars
        .lock()
        .unwrap()
        .put_event(calendar_event("e1", &["work"], "Standup"));
    calendar_sync(&ctx, &mock, connection).await;
    let mut events = ctx.bus.subscribe();
    let id = retitle(&ctx, "Standup", "Daily standup").await;
    // Another device renames it too as the new event goes up, so the call
    // that takes it went over a state this device hasn't seen.
    calendars.lock().unwrap().before_set = Some(|server| {
        server.put_event(calendar_event("e1", &["work"], "Team standup"));
    });
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    // So the edit waited for a pull, and the other device's change wins,
    // as ever.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert!(sets[0]["create"].get(format!("n{planning}")).is_some());
    let title = calendars
        .lock()
        .unwrap()
        .events
        .iter()
        .find(|event| event["id"] == "e1")
        .map(|event| event["title"].clone());
    assert_eq!(title, Some(json!("Team standup")));
    assert_eq!(
        conflicts_told(&mut events),
        [(id, Some("Daily standup".to_owned()))]
    );
    mock.task.abort();
}

#[tokio::test]
async fn jmap_edits_of_events_the_server_lost_go_up_anew() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = retitle(&ctx, "Standup", "Daily standup").await;
    // The server lost the event without a new state to tell of it, so the
    // edit goes over the state it synced to and finds nothing.
    calendars.lock().unwrap().before_set = Some(|server| {
        server.events.retain(|event| event["id"] != "e1");
    });
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["update"]["e1"]["title"], "Daily standup");
    assert!(waits_to_go_up(&ctx, id).await);
    // The next sync takes it up as a new event.
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    let created = &sets[1]["create"][format!("n{id}")];
    assert_eq!(created["uid"], "e1@calendar.example");
    assert_eq!(created["title"], "Daily standup");
    assert_eq!(
        event_row(&ctx, id).await.caldav_href.as_deref(),
        Some("new1")
    );
    assert!(!waits_to_go_up(&ctx, id).await);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_changes_of_a_call_turned_down_whole_go_again_one_by_one() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    // An event the server can't take turns down the call it goes in.
    calendars.lock().unwrap().refuse_call = Some("Broken");
    let (planning, broken) = ctx
        .calendar_db
        .write(|conn| {
            let work = repo::caldav::default_calendar(conn, 1)?.unwrap();
            let mut ids = Vec::new();
            for (uid, title) in [
                ("planning@this.device", "Planning"),
                ("broken@this.device", "Broken"),
            ] {
                let id = repo::calendar::insert_local(
                    conn,
                    1,
                    Some(work.id),
                    uid,
                    title,
                    None,
                    None,
                    None,
                    None,
                    "me@test.dev",
                    &[],
                    1_797_840_000_000,
                    1_797_843_600_000,
                    false,
                )?;
                repo::calendar::mark_dirty(conn, id)?;
                ids.push(id);
            }
            Ok((ids[0], ids[1]))
        })
        .await
        .unwrap();
    let synced = calendar_upload(&ctx, &mock, connection).await;
    let sets = mock.calls("CalendarEvent/set");
    let sizes = sets
        .iter()
        .map(|set| set["create"].as_object().map_or(0, |create| create.len()))
        .collect::<Vec<_>>();
    assert_eq!(sizes, [2, 1, 1]);
    // The other one went up, and the one refused waits, its reason told.
    assert_eq!(
        event_row(&ctx, planning).await.caldav_href.as_deref(),
        Some("new1")
    );
    assert!(!waits_to_go_up(&ctx, planning).await);
    assert!(waits_to_go_up(&ctx, broken).await);
    let error = synced.calendar_error.unwrap();
    assert!(error.contains("can't take Broken"), "{error}");
    mock.task.abort();
}

#[tokio::test]
async fn jmap_deletions_leave_events_in_calendars_this_app_cant_take_them_out_of() {
    let (_dir, ctx, _config) = fixture().await;
    let mut private = writable_calendar("private", "Private", 3);
    private["isSubscribed"] = json!(false);
    let (server, calendars) = calendars_server(
        vec![
            writable_calendar("work", "Work", 1),
            jmap_calendar("archive", "Archive", 2),
            private,
        ],
        vec![
            calendar_event("e1", &["work", "archive"], "Standup"),
            calendar_event("e2", &["work", "private"], "Lunch"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (standup, lunch) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
    );
    ctx.calendar_db
        .write(move |conn| {
            repo::calendar::mark_deleted(conn, standup)?;
            repo::calendar::mark_deleted(conn, lunch)
        })
        .await
        .unwrap();
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    // They go only out of the calendar they show in here, one read-only
    // and the other not subscribed to.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].get("destroy"), None);
    assert_eq!(
        sets[0]["update"],
        json!({"e1": {"calendarIds/work": null}, "e2": {"calendarIds/work": null}})
    );
    let kept = calendars
        .lock()
        .unwrap()
        .events
        .iter()
        .map(|event| (event["id"].clone(), event["calendarIds"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        kept,
        [
            (json!("e1"), json!({"archive": true})),
            (json!("e2"), json!({"private": true}))
        ]
    );
    // Here the one read-only shows where the server keeps it, as no new
    // event, and the other no longer shows.
    assert!(synced.new_events.is_empty());
    assert_eq!(
        events_here(&ctx).await,
        [("Standup".to_owned(), true, false)]
    );
    let archive = ctx
        .calendar_db
        .read(move |conn| {
            Ok(repo::caldav::connection_calendars(conn, connection)?
                .into_iter()
                .find(|calendar| calendar.url == "archive")
                .map(|calendar| calendar.id))
        })
        .await
        .unwrap();
    let row = event_row(&ctx, event_id(&ctx, "Standup").await).await;
    assert_eq!(row.event.calendar_id, archive);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_edits_the_server_has_already_take_its_copy() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = retitle(&ctx, "Standup", "Team standup").await;
    // Another device made the same change, and gave it a place.
    let mut renamed = calendar_event("e1", &["work"], "Team standup");
    renamed["locations"] = json!({"l1": {"@type": "Location", "name": "Room 1"}});
    calendars.lock().unwrap().put_event(renamed);
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(synced.changed);
    assert_eq!(synced.calendar_error, None);
    // Nothing goes up, and the copy here reads the server's.
    assert!(mock.calls("CalendarEvent/set").is_empty());
    assert!(!waits_to_go_up(&ctx, id).await);
    let row = event_row(&ctx, id).await;
    assert_eq!(row.event.summary.as_deref(), Some("Team standup"));
    assert_eq!(row.event.location.as_deref(), Some("Room 1"));
    mock.task.abort();
}

#[tokio::test]
async fn jmap_events_made_here_that_the_server_has_already_go_up_as_edits() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = ctx
        .calendar_db
        .write(|conn| {
            let work = repo::caldav::default_calendar(conn, 1)?.unwrap();
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(work.id),
                "planning@this.device",
                "Planning",
                None,
                None,
                None,
                None,
                "me@test.dev",
                &[],
                1_797_840_000_000,
                1_797_843_600_000,
                false,
            )?;
            repo::calendar::mark_dirty(conn, id)?;
            Ok(id)
        })
        .await
        .unwrap();
    // It went up before, and the answer was lost.
    let mut planning = calendar_event("e1", &["work"], "Planning");
    planning["uid"] = json!("planning@this.device");
    calendars.lock().unwrap().put_event(planning);
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    // The server's event takes the copy here, with no second one.
    let sets = mock.calls("CalendarEvent/set");
    assert!(
        sets.iter().all(|set| set.get("create").is_none()),
        "{sets:?}"
    );
    assert_eq!(calendars.lock().unwrap().events.len(), 1);
    assert_eq!(event_row(&ctx, id).await.caldav_href.as_deref(), Some("e1"));
    assert!(!waits_to_go_up(&ctx, id).await);
    assert_eq!(shown_events(&ctx).await, showing(&[("Planning", "Work")]));
    mock.task.abort();
}

#[tokio::test]
async fn jmap_changes_to_a_calendar_turned_read_only_give_way_to_the_servers() {
    let (_dir, ctx, _config) = fixture().await;
    let work = writable_calendar("work", "Work", 1);
    let (server, calendars) = calendars_server(
        vec![work.clone(), writable_calendar("home", "Home", 2)],
        vec![
            calendar_event("e1", &["work"], "Standup"),
            calendar_event("e2", &["work"], "Lunch"),
            calendar_event("e3", &["home"], "Dentist"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let mut events = ctx.bus.subscribe();
    let standup = retitle(&ctx, "Standup", "Daily standup").await;
    retitle(&ctx, "Dentist", "Dentist at nine").await;
    let lunch = event_id(&ctx, "Lunch").await;
    delete_here(&ctx, lunch, false).await;

    // The calendar turns read-only on the server before the changes go. The
    // user can't take them back there, so the server's events return, and
    // the edit stays as a copy.
    let mut read_only = work;
    read_only["myRights"] =
        json!({"mayReadItems": true, "mayRSVP": true, "mayUpdatePrivate": true});
    calendars.lock().unwrap().put_calendar(read_only);
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert!(synced.changed);
    assert_eq!(synced.calendar_error, None);
    assert_eq!(
        events_here(&ctx).await,
        [
            ("Daily standup (conflict copy)".to_owned(), false, false),
            ("Dentist at nine".to_owned(), true, false),
            ("Lunch".to_owned(), true, false),
            ("Standup".to_owned(), true, false),
        ]
    );
    assert_eq!(
        conflicts_told(&mut events),
        [(standup, Some("Daily standup".to_owned()))]
    );
    // Only the change of the other calendar went to the server.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(
        sets[0]["update"],
        json!({"e3": {"title": "Dentist at nine"}})
    );
    assert_eq!(sets[0].get("destroy"), None);
    // Nothing is left to go up.
    calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(mock.calls("CalendarEvent/set").len(), 1);
    assert_eq!(events_here(&ctx).await.len(), 4);
    mock.task.abort();
}

/// Queues changes of dates of the series `id`, as the editor does: each date
/// with its new title, or none for a deleted one. Returns them as they go up.
async fn change_dates(
    ctx: &SyncCtx,
    id: i64,
    dates: &[(i64, Option<&str>)],
) -> Vec<crate::caldav::task::QueuedOccurrence> {
    use crate::caldav::task::{
        OCCURRENCE_KIND, OccurrenceChange, QueuedOccurrence, keep_waiting_occurrences,
    };
    let changes = dates
        .iter()
        .map(|(occurrence, title)| QueuedOccurrence {
            event_id: id,
            occurrence: *occurrence,
            change: title.map(|title| OccurrenceChange {
                summary: Some(title.to_owned()),
                ..OccurrenceChange::default()
            }),
            at: 1_797_000_000_000,
            schedule: false,
        })
        .collect::<Vec<_>>();
    let queued = changes.clone();
    ctx.calendar_db
        .write(move |conn| {
            for change in &queued {
                let payload = serde_json::to_value(change)?;
                repo::actions::enqueue(conn, 1, OCCURRENCE_KIND, None, None, &payload, None)?;
            }
            keep_waiting_occurrences(conn, 1).map(|_| ())
        })
        .await
        .unwrap();
    changes
}

/// Sends the changes `dates` of one series after a sync, as the account's
/// calendar task does. Whether each changed anything here.
async fn send_dates(
    ctx: &SyncCtx,
    mock: &Mock,
    connection: i64,
    dates: &[crate::caldav::task::QueuedOccurrence],
) -> Vec<bool> {
    ctx.calendar_db
        .write(|conn| crate::caldav::task::keep_waiting_occurrences(conn, 1).map(|_| ()))
        .await
        .unwrap();
    let place = mock.place();
    let mut changed = Vec::new();
    for date in dates {
        let row = event_row(ctx, date.event_id).await;
        let sent = super::super::calendars::change_occurrence(
            &ctx.calendar_db,
            &ctx.bus,
            &place,
            connection,
            &row,
            date,
        );
        changed.push(sent.await.unwrap());
    }
    changed
}

#[tokio::test]
async fn jmap_dates_changed_in_a_calendar_turned_read_only_give_way_to_the_servers() {
    // The second and the third week's, at 9:00 in Madrid.
    const SECOND: i64 = 1_798_444_800_000;
    const THIRD: i64 = 1_799_049_600_000;
    let (_dir, ctx, _config) = fixture().await;
    let work = writable_calendar("work", "Work", 1);
    let series = |id: &str, title: &str| {
        let mut event = calendar_event(id, &["work"], title);
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        event
    };
    let (server, calendars) = calendars_server(
        vec![work.clone()],
        vec![
            series("e1", "Standup"),
            series("e2", "Lunch"),
            series("e3", "Review"),
            series("e4", "Choir"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let mut told = ctx.bus.subscribe();
    let (standup, lunch) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
    );
    let (review, choir) = (
        event_id(&ctx, "Review").await,
        event_id(&ctx, "Choir").await,
    );
    // Changed dates, deleted dates, and dates of a series that was edited or
    // deleted as well.
    let changed = [
        (SECOND, Some("Standup outside")),
        (THIRD, Some("Standup online")),
    ];
    let standups = change_dates(&ctx, standup, &changed).await;
    let lunches = change_dates(&ctx, lunch, &[(SECOND, None), (THIRD, None)]).await;
    let reviews = change_dates(&ctx, review, &[(SECOND, Some("Long review"))]).await;
    retitle(&ctx, "Review", "Code review").await;
    let choirs = change_dates(&ctx, choir, &[(SECOND, Some("Concert"))]).await;
    delete_here(&ctx, choir, false).await;
    // One that the server turned down for good before.
    let id = ctx
        .calendar_db
        .write(move |conn| {
            let payload = json!({"eventId": lunch, "occurrence": SECOND, "at": 1});
            let kind = crate::caldav::task::OCCURRENCE_KIND;
            let id = repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
            repo::actions::set_state(conn, id, "failed", Some("read-only"))?;
            Ok(id)
        })
        .await
        .unwrap();

    let mut read_only = work;
    read_only["myRights"] = json!({"mayReadItems": true, "mayUpdatePrivate": true});
    calendars.lock().unwrap().put_calendar(read_only);
    calendar_upload(&ctx, &mock, connection).await;
    // The first date of a series takes the others along, so there is one
    // copy of it. The edited and the deleted series are settled by then.
    assert_eq!(
        send_dates(&ctx, &mock, connection, &standups).await,
        [true, false]
    );
    assert_eq!(
        send_dates(&ctx, &mock, connection, &lunches).await,
        [true, false]
    );
    assert_eq!(send_dates(&ctx, &mock, connection, &reviews).await, [false]);
    assert_eq!(send_dates(&ctx, &mock, connection, &choirs).await, [false]);
    assert!(mock.calls("CalendarEvent/set").is_empty());
    assert_eq!(
        events_here(&ctx).await,
        [
            ("Choir".to_owned(), true, false),
            ("Code review (conflict copy)".to_owned(), false, false),
            ("Lunch".to_owned(), true, false),
            ("Review".to_owned(), true, false),
            ("Standup".to_owned(), true, false),
            ("Standup (conflict copy)".to_owned(), false, false),
        ]
    );
    let mut told = overruled(&mut told);
    told.sort();
    let mut lost = [
        (review, Some("Code review".to_owned()), true),
        (standup, Some("Standup".to_owned()), true),
        (lunch, Some("Lunch".to_owned()), false),
        (choir, Some("Choir".to_owned()), false),
    ];
    lost.sort();
    assert_eq!(told, lost);
    // The copies have the changed dates, and the server's series none.
    let copy = async |title| {
        let id = event_id(&ctx, title).await;
        event_row(&ctx, id).await.ical_raw.unwrap()
    };
    let kept = copy("Standup (conflict copy)").await;
    assert!(kept.contains("SUMMARY:Standup outside") && kept.contains("SUMMARY:Standup online"));
    assert!(
        copy("Code review (conflict copy)")
            .await
            .contains("SUMMARY:Long review")
    );
    for title in ["Standup", "Lunch", "Review", "Choir"] {
        let shown = copy(title).await;
        assert!(
            !shown.contains("RECURRENCE-ID") && !shown.contains("EXDATE"),
            "{shown}"
        );
    }
    // Nothing waits, and Settings has nothing left to say.
    let (waiting, failed, connections) = ctx
        .calendar_db
        .read(move |conn| {
            Ok((
                repo::actions::waiting_occurrences(conn, 1)?,
                repo::actions::get(conn, id)?.unwrap().state,
                repo::caldav::list_connections(conn)?,
            ))
        })
        .await
        .unwrap();
    assert!(waiting.is_empty(), "{waiting:?}");
    assert_eq!(failed, "done");
    assert_eq!(connections[0].last_error, None);
    mock.task.abort();
}

/// The server turned the waiting changes of dates of the event `id` down
/// for good.
async fn dates_failed(ctx: &SyncCtx, id: i64) {
    ctx.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET state = 'failed', last_error = 'refused'
                 WHERE kind = 'cal_occurrence' AND state = 'pending'
                   AND json_extract(payload, '$.eventId') = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The change of a date of the event `id` is on its server.
async fn dates_done(ctx: &SyncCtx, id: i64) {
    ctx.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET state = 'done'
                 WHERE kind = 'cal_occurrence' AND json_extract(payload, '$.eventId') = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// The copy of the event `id` here reads `copy`, as once a date of it was
/// changed or answered.
async fn written_here(ctx: &SyncCtx, id: i64, copy: String) {
    ctx.calendar_db
        .write(move |conn| repo::calendar::set_ical_raw(conn, id, &copy))
        .await
        .unwrap();
}

/// What Settings says of the first calendar connection.
async fn told_in_settings(ctx: &SyncCtx) -> Option<String> {
    ctx.calendar_db
        .read(|conn| Ok(repo::caldav::list_connections(conn)?.remove(0).last_error))
        .await
        .unwrap()
}

/// Dates that failed for good before their calendar turned read-only, or
/// before this app knew what to make of that, give way at the next sync,
/// with nothing waiting to go up.
#[tokio::test]
async fn jmap_dates_that_failed_before_give_way_in_a_read_only_calendar() {
    const SECOND: i64 = 1_798_444_800_000;
    const THIRD: i64 = 1_799_049_600_000;
    let (_dir, ctx, _config) = fixture().await;
    let work = writable_calendar("work", "Work", 1);
    let series = |id: &str, title: &str| {
        let mut event = calendar_event(id, &["work"], title);
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        event
    };
    let (server, calendars) = calendars_server(
        vec![work.clone()],
        vec![
            series("e1", "Standup"),
            series("e2", "Lunch"),
            series("e3", "Review"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (standup, lunch, review) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
        event_id(&ctx, "Review").await,
    );
    change_dates(&ctx, standup, &[(SECOND, Some("Standup outside"))]).await;
    change_dates(&ctx, lunch, &[(SECOND, None)]).await;
    change_dates(&ctx, review, &[(SECOND, Some("Long review"))]).await;
    for id in [standup, lunch, review] {
        dates_failed(&ctx, id).await;
    }
    // The server's copy came over the changed date of the review since.
    calendars
        .lock()
        .unwrap()
        .put_event(series("e3", "Code review"));
    let mut told = ctx.bus.subscribe();
    // While the calendar takes changes, another one can make up for them.
    calendar_sync(&ctx, &mock, connection).await;
    assert!(conflicts_told(&mut told).is_empty());
    assert_eq!(told_in_settings(&ctx).await.as_deref(), Some("refused"));

    let mut read_only = work;
    read_only["myRights"] = json!({"mayReadItems": true});
    calendars.lock().unwrap().put_calendar(read_only);
    assert!(calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(
        events_here(&ctx).await,
        [
            ("Code review".to_owned(), true, false),
            ("Code review (conflict copy)".to_owned(), false, false),
            ("Lunch".to_owned(), true, false),
            ("Standup".to_owned(), true, false),
            ("Standup (conflict copy)".to_owned(), false, false),
        ]
    );
    // In the order the events came here, which the server chooses.
    let mut copies = [
        (standup, Some("Standup".to_owned())),
        (review, Some("Code review".to_owned())),
    ];
    copies.sort();
    assert_eq!(conflicts_told(&mut told), copies);
    let copy = async |title| {
        let id = event_id(&ctx, title).await;
        event_row(&ctx, id).await.ical_raw.unwrap()
    };
    for (title, date) in [
        ("Standup (conflict copy)", "SUMMARY:Standup outside"),
        ("Code review (conflict copy)", "SUMMARY:Long review"),
    ] {
        let kept = copy(title).await;
        assert!(kept.contains(date), "{kept}");
    }
    for title in ["Standup", "Lunch", "Code review"] {
        let shown = copy(title).await;
        assert!(
            !shown.contains("RECURRENCE-ID") && !shown.contains("EXDATE"),
            "{shown}"
        );
    }
    assert_eq!(told_in_settings(&ctx).await, None);
    // Once is enough.
    assert!(!calendar_sync(&ctx, &mock, connection).await.changed);
    assert!(conflicts_told(&mut told).is_empty());

    // A changed date that failed counts too when only a deleted one waits.
    calendars
        .lock()
        .unwrap()
        .put_calendar(writable_calendar("work", "Work", 1));
    calendar_sync(&ctx, &mock, connection).await;
    change_dates(&ctx, lunch, &[(SECOND, Some("Lunch outside"))]).await;
    dates_failed(&ctx, lunch).await;
    let deleted = change_dates(&ctx, lunch, &[(THIRD, None)]).await;
    let mut read_only = jmap_calendar("work", "Work", 1);
    read_only["myRights"] = json!({"mayReadItems": true});
    calendars.lock().unwrap().put_calendar(read_only);
    calendar_sync(&ctx, &mock, connection).await;
    assert!(conflicts_told(&mut told).is_empty());
    assert_eq!(send_dates(&ctx, &mock, connection, &deleted).await, [true]);
    assert_eq!(
        conflicts_told(&mut told),
        [(lunch, Some("Lunch".to_owned()))]
    );
    let kept = copy("Lunch (conflict copy)").await;
    assert!(kept.contains("SUMMARY:Lunch outside"), "{kept}");
    assert_eq!(told_in_settings(&ctx).await, None);
    assert!(mock.calls("CalendarEvent/set").is_empty());
    mock.task.abort();
}

/// Dates changed in a meeting someone else organizes give way like those in
/// a read-only calendar, also ones that failed for good before. What is the
/// user's own there stays theirs to change.
#[tokio::test]
async fn jmap_dates_changed_in_a_meeting_someone_else_organizes_give_way() {
    use crate::caldav::task::{OCCURRENCE_KIND, OccurrenceChange, QueuedOccurrence};
    const SECOND: i64 = 1_798_444_800_000;
    const THIRD: i64 = 1_799_049_600_000;
    let (_dir, ctx, _config) = fixture().await;
    let meeting = |id: &str, title: &str| {
        let mut event = calendar_event(id, &["work"], title);
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        event["isOrigin"] = json!(false);
        event["organizerCalendarAddress"] = json!("mailto:boss@calendar.example");
        event["participants"] = json!({
            "p1": {
                "@type": "Participant", "calendarAddress": "mailto:boss@calendar.example",
                "roles": {"owner": true, "attendee": true}
            },
            "p2": {
                "@type": "Participant", "calendarAddress": "mailto:me@test.dev",
                "roles": {"attendee": true}, "participationStatus": "accepted"
            }
        });
        event
    };
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![
            meeting("e1", "Standup"),
            meeting("e2", "Lunch"),
            meeting("e3", "Choir"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (standup, lunch, choir) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
        event_id(&ctx, "Choir").await,
    );
    let mut told = ctx.bus.subscribe();
    let dates = [(SECOND, Some("Standup outside")), (THIRD, None)];
    let dates = change_dates(&ctx, standup, &dates).await;
    assert_eq!(
        send_dates(&ctx, &mock, connection, &dates).await,
        [true, false]
    );
    assert_eq!(
        conflicts_told(&mut told),
        [(standup, Some("Standup".to_owned()))]
    );

    // Only a deleted date: it comes back, and there is nothing to copy.
    let deleted = change_dates(&ctx, choir, &[(THIRD, None)]).await;
    assert_eq!(send_dates(&ctx, &mock, connection, &deleted).await, [true]);
    assert_eq!(
        overruled(&mut told),
        [(choir, Some("Choir".to_owned()), false)]
    );

    // A changed date that failed before, and one with only a category of
    // the user's own, which a later change can still make up for.
    change_dates(&ctx, lunch, &[(SECOND, Some("Lunch outside"))]).await;
    let labelled = QueuedOccurrence {
        event_id: choir,
        occurrence: SECOND,
        change: Some(OccurrenceChange {
            editor: Some(crate::calendar::editor::EventEditorPatch {
                categories: Some(vec!["Music".to_owned()]),
                ..Default::default()
            }),
            ..Default::default()
        }),
        at: 1_797_000_000_000,
        schedule: false,
    };
    ctx.calendar_db
        .write(move |conn| {
            let payload = serde_json::to_value(&labelled)?;
            repo::actions::enqueue(conn, 1, OCCURRENCE_KIND, None, None, &payload, None)?;
            crate::caldav::task::keep_waiting_occurrences(conn, 1).map(|_| ())
        })
        .await
        .unwrap();
    for id in [lunch, choir] {
        dates_failed(&ctx, id).await;
    }
    assert!(calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(
        conflicts_told(&mut told),
        [(lunch, Some("Lunch".to_owned()))]
    );
    assert_eq!(told_in_settings(&ctx).await.as_deref(), Some("refused"));
    assert_eq!(
        events_here(&ctx).await,
        [
            ("Choir".to_owned(), true, false),
            ("Lunch".to_owned(), true, false),
            ("Lunch (conflict copy)".to_owned(), false, false),
            ("Standup".to_owned(), true, false),
            ("Standup (conflict copy)".to_owned(), false, false),
        ]
    );
    let copy = async |title| {
        let id = event_id(&ctx, title).await;
        event_row(&ctx, id).await.ical_raw.unwrap()
    };
    for (title, date) in [
        ("Standup (conflict copy)", "SUMMARY:Standup outside"),
        ("Lunch (conflict copy)", "SUMMARY:Lunch outside"),
    ] {
        let kept = copy(title).await;
        assert!(kept.contains(date), "{kept}");
    }
    for title in ["Standup", "Lunch"] {
        let shown = copy(title).await;
        assert!(
            !shown.contains("RECURRENCE-ID") && !shown.contains("EXDATE"),
            "{shown}"
        );
    }
    let left = ctx
        .calendar_db
        .read(move |conn| repo::actions::failed_occurrences(conn, choir))
        .await
        .unwrap();
    assert_eq!(left.len(), 1);

    // Once the server has the same, the failed change ends without a word.
    let mut choir_there = meeting("e3", "Choir");
    choir_there["recurrenceOverrides"] = json!({
        "2026-12-28T09:00:00": {"keywords": {"Music": true}}
    });
    calendars.lock().unwrap().put_event(choir_there);
    calendar_sync(&ctx, &mock, connection).await;
    assert!(conflicts_told(&mut told).is_empty());
    assert_eq!(told_in_settings(&ctx).await, None);
    let left = ctx
        .calendar_db
        .read(move |conn| repo::actions::failed_occurrences(conn, choir))
        .await
        .unwrap();
    assert!(left.is_empty());
    assert!(copy("Choir").await.contains("Music"));
    assert!(mock.calls("CalendarEvent/set").is_empty());
    mock.task.abort();
}

/// A changed date that failed for good stays that way, with its message in
/// Settings, once its series was moved to other days, also in a calendar that
/// turned read-only: nothing else has what was changed. A deleted one ends.
#[tokio::test]
async fn jmap_failed_changes_of_dates_a_moved_series_no_longer_has_stay() {
    const SECOND: i64 = 1_798_444_800_000;
    let (_dir, ctx, _config) = fixture().await;
    let work = writable_calendar("work", "Work", 1);
    let series = |id: &str, title: &str, start: &str| {
        let mut event = calendar_event(id, &["work"], title);
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        event["start"] = json!(start);
        event
    };
    let monday = "2026-12-21T09:00:00";
    let (server, calendars) = calendars_server(
        vec![work.clone()],
        vec![
            series("e1", "Standup", monday),
            series("e2", "Lunch", monday),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (standup, lunch) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
    );
    change_dates(&ctx, standup, &[(SECOND, Some("Standup outside"))]).await;
    change_dates(&ctx, lunch, &[(SECOND, None)]).await;
    for id in [standup, lunch] {
        dates_failed(&ctx, id).await;
    }
    {
        let mut calendars = calendars.lock().unwrap();
        for (id, title) in [("e1", "Standup"), ("e2", "Lunch")] {
            calendars.put_event(series(id, title, "2026-12-22T09:00:00"));
        }
    }
    let mut told = ctx.bus.subscribe();
    let left = async |id| {
        ctx.calendar_db
            .read(move |conn| repo::actions::failed_occurrences(conn, id))
            .await
            .unwrap()
            .len()
    };
    let mut read_only = work;
    read_only["myRights"] = json!({"mayReadItems": true});
    for turned in [None, Some(read_only)] {
        if let Some(calendar) = turned {
            calendars.lock().unwrap().put_calendar(calendar);
        }
        calendar_sync(&ctx, &mock, connection).await;
        assert_eq!((left(standup).await, left(lunch).await), (1, 0));
        assert_eq!(told_in_settings(&ctx).await.as_deref(), Some("refused"));
        assert!(overruled(&mut told).is_empty());
        assert_eq!(events_here(&ctx).await.len(), 2);
    }

    // Then the date stays on its own, once, also in the read-only calendar.
    for kept in [true, false] {
        assert_eq!(keep_gone_dates(&ctx).await, kept);
        let once = (standup, Some("Standup".to_owned()), true);
        assert_eq!(
            overruled(&mut told),
            if kept { vec![once] } else { Vec::new() }
        );
        calendar_upload(&ctx, &mock, connection).await;
        assert_eq!(told_in_settings(&ctx).await, None);
        assert_eq!(
            events_here(&ctx).await,
            [
                ("Lunch".to_owned(), true, false),
                ("Standup".to_owned(), true, false),
                ("Standup outside (conflict copy)".to_owned(), false, false),
            ]
        );
    }
    let copy = event_id(&ctx, "Standup outside (conflict copy)").await;
    let copy = event_row(&ctx, copy).await;
    assert_eq!((copy.event.starts_at, copy.event.rrule), (SECOND, None));
    assert!(mock.calls("CalendarEvent/set").is_empty());
    mock.task.abort();
}

/// A date deleted here goes up in the next cycle of the account's calendars,
/// whatever the copy here says of it, and ends without a request when the
/// server's series leaves it out or cancelled it.
#[tokio::test]
async fn jmap_dates_deleted_here_go_up_in_the_next_cycle() {
    const SECOND: i64 = 1_798_444_800_000;
    let excluded = json!({"2026-12-28T09:00:00": {"excluded": true}});
    let cancelled = json!({"2026-12-28T09:00:00": {"status": "cancelled"}});
    for (there, title, failed, sent) in [
        // Nothing changed on the server.
        (None, None, false, Some("excluded")),
        // The series changed there and still has the date.
        (
            Some(("title", json!("Renamed"))),
            None,
            false,
            Some("excluded"),
        ),
        (
            Some(("recurrenceOverrides", excluded.clone())),
            None,
            false,
            None,
        ),
        (
            Some(("recurrenceOverrides", cancelled.clone())),
            None,
            false,
            None,
        ),
        // Deletions that failed for good before.
        (None, None, true, None),
        (Some(("recurrenceOverrides", excluded)), None, true, None),
        (Some(("recurrenceOverrides", cancelled)), None, true, None),
        // A changed date.
        (
            None,
            Some("Standup outside"),
            false,
            Some("Standup outside"),
        ),
    ] {
        let case = format!("{there:?} {title:?} {failed}");
        let (_dir, ctx, _config) = fixture().await;
        let mut event = calendar_event("e1", &["work"], "Standup");
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        let (server, calendars) = calendars_server(
            vec![writable_calendar("work", "Work", 1)],
            vec![event.clone()],
        );
        let mock = server.start().await;
        let connection = calendars_offered(&ctx, &mock).await;
        calendar_sync(&ctx, &mock, connection).await;
        let origin = mock.connected.client.session().api_url().to_owned();
        let origin = origin.trim_end_matches("/api").to_owned();
        ctx.credentials
            .store(1, Slot::Password, "example-password")
            .unwrap();
        ctx.db
            .write(move |conn| {
                conn.execute("UPDATE accounts SET jmap_url = ?1 WHERE id = 1", [origin])?;
                Ok(())
            })
            .await
            .unwrap();
        let standup = event_id(&ctx, "Standup").await;
        change_dates(&ctx, standup, &[(SECOND, title)]).await;
        if failed {
            dates_failed(&ctx, standup).await;
        }
        let stays = failed && there.is_none();
        if let Some((member, value)) = there {
            event[member] = value;
            calendars.lock().unwrap().put_event(event);
        }
        let mut told = ctx.bus.subscribe();
        for _ in 0..2 {
            crate::caldav::task::run_cycle(&ctx).await;
        }
        let sets = mock.calls("CalendarEvent/set");
        assert_eq!(sets.len(), usize::from(sent.is_some()), "{case} {sets:?}");
        if let Some(sent) = sent {
            assert!(sets[0]["update"].to_string().contains(sent), "{sets:?}");
        }
        let open = ctx
            .calendar_db
            .read(move |conn| repo::actions::open_occurrences(conn, standup))
            .await
            .unwrap();
        assert_eq!(open.len(), usize::from(stays), "{case} {open:?}");
        let error = told_in_settings(&ctx).await;
        assert_eq!(error.as_deref(), stays.then_some("refused"), "{case}");
        assert!(overruled(&mut told).is_empty(), "{case}");
        assert!(owed_mail(&ctx).await.is_empty(), "{case}");
        mock.task.abort();
    }
}

/// As a CalDAV server's, a date changed again or deleted while its first
/// change is on its way ends as it was left last, whatever became of that one.
#[tokio::test]
async fn jmap_dates_changed_again_while_they_go_up_end_as_they_were_left() {
    const SECOND: i64 = 1_798_444_800_000;
    const SET: &str = "CalendarEvent/set";
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum First {
        /// Its turn comes after the second was made.
        Waits,
        Refused,
        AnswerLost,
        /// The app is closed before its answer.
        Closed,
    }
    for second in [Some("Later"), None] {
        for first in [
            First::Waits,
            First::Refused,
            First::AnswerLost,
            First::Closed,
        ] {
            let case = format!("{first:?}, then {second:?}");
            let (_dir, ctx, _config) = fixture().await;
            let mut event = calendar_event("e1", &["work"], "Standup");
            event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
            let (server, calendars) =
                calendars_server(vec![writable_calendar("work", "Work", 1)], vec![event]);
            let (holds, loses) = (server.holds.clone(), server.loses.clone());
            let mock = server.start().await;
            let connection = calendars_offered(&ctx, &mock).await;
            calendar_sync(&ctx, &mock, connection).await;
            let origin = mock.connected.client.session().api_url().to_owned();
            let origin = origin.trim_end_matches("/api").to_owned();
            ctx.credentials
                .store(1, Slot::Password, "example-password")
                .unwrap();
            ctx.db
                .write(move |conn| {
                    conn.execute("UPDATE accounts SET jmap_url = ?1 WHERE id = 1", [origin])?;
                    Ok(())
                })
                .await
                .unwrap();
            let standup = event_id(&ctx, "Standup").await;
            let mut told = ctx.bus.subscribe();
            change_dates(&ctx, standup, &[(SECOND, Some("Earlier"))]).await;

            let held = match first {
                First::Waits => "CalendarEvent/changes",
                _ => SET,
            };
            let before = mock.calls(held).len();
            *holds.lock().unwrap() = Some(held);
            if first == First::Refused {
                let refused = json!({"type": "forbidden", "description": "refused"});
                calendars.lock().unwrap().refuse = Some(refused);
            }
            let lost = matches!(first, First::AnswerLost | First::Closed);
            *loses.lock().unwrap() = lost.then_some(SET);
            let again = async {
                while mock.calls(held).len() == before {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                assert_eq!(date_states(&ctx).await, ["inflight"], "{case}");
                change_dates(&ctx, standup, &[(SECOND, second)]).await;
                calendars.lock().unwrap().refuse = None;
            };
            if first == First::Closed {
                tokio::select! {
                    () = crate::caldav::task::run_cycle(&ctx) => panic!("it wasn't held"),
                    () = again => {}
                }
                *holds.lock().unwrap() = None;
                ctx.calendar_db
                    .write(|conn| repo::actions::recover_inflight(conn).map(|_| ()))
                    .await
                    .unwrap();
            } else {
                let again = async {
                    again.await;
                    *holds.lock().unwrap() = None;
                };
                tokio::join!(crate::caldav::task::run_cycle(&ctx), again);
            }
            for _ in 0..2 {
                crate::caldav::task::run_cycle(&ctx).await;
            }

            assert_eq!(date_states(&ctx).await, ["cancelled", "done"], "{case}");
            let sets = mock.calls(SET).len();
            assert_eq!(sets, if first == First::Waits { 1 } else { 2 }, "{case}");
            let there = calendars.lock().unwrap().events.clone();
            assert_eq!(there.len(), 1, "{case}");
            let date = &there[0]["recurrenceOverrides"]["2026-12-28T09:00:00"];
            match second {
                Some(title) => assert_eq!(date["title"], title, "{case} {date}"),
                None => assert_eq!(date["excluded"], true, "{case} {date}"),
            }
            let copy = event_row(&ctx, standup).await.ical_raw.unwrap();
            assert!(!copy.contains("Earlier"), "{case} {copy}");
            let shown = shown_events(&ctx).await;
            assert_eq!(shown.len(), 1, "no conflict copy, {case} {shown:?}");
            assert_eq!(told_in_settings(&ctx).await, None, "{case}");
            assert!(overruled(&mut told).is_empty(), "{case}");
            mock.task.abort();
        }
    }
}

/// The states of the changes of dates, oldest first.
async fn date_states(ctx: &SyncCtx) -> Vec<String> {
    ctx.calendar_db
        .read(|conn| {
            let states = conn
                .prepare(
                    "SELECT state FROM pending_actions WHERE kind = 'cal_occurrence' ORDER BY id",
                )?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(states)
        })
        .await
        .unwrap()
}

/// What the account's calendar task does with the dates changed here that
/// their series no longer have, between a sync and the changes of dates.
async fn keep_gone_dates(ctx: &SyncCtx) -> bool {
    crate::caldav::gone_dates::keep(&ctx.calendar_db, &ctx.bus, 1)
        .await
        .unwrap()
}

/// A date changed in a meeting someone else organizes, which moved before
/// the change went up, stays on this device, and nobody gets mail for it. The
/// other dates of the series give way as they would without it, and a
/// deletion is told of only when the date is there again.
#[tokio::test]
async fn jmap_dates_a_moved_meeting_no_longer_has_are_kept_on_this_device() {
    const SECOND: i64 = 1_798_444_800_000;
    const THIRD: i64 = 1_799_049_600_000;
    const HOUR: i64 = 3_600_000;
    let (_dir, ctx, _config) = fixture().await;
    let meeting = |id: &str, title: &str| {
        let mut event = calendar_event(id, &["work"], title);
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        event["isOrigin"] = json!(false);
        event["organizerCalendarAddress"] = json!("mailto:boss@calendar.example");
        event["participants"] = json!({
            "p1": {
                "@type": "Participant", "calendarAddress": "mailto:boss@calendar.example",
                "roles": {"owner": true, "attendee": true}
            },
            "p2": {
                "@type": "Participant", "calendarAddress": "mailto:me@test.dev",
                "roles": {"attendee": true}, "participationStatus": "accepted"
            }
        });
        event
    };
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![meeting("e1", "Standup"), meeting("e2", "Lunch")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (standup, lunch) = (
        event_id(&ctx, "Standup").await,
        event_id(&ctx, "Lunch").await,
    );
    let mut told = ctx.bus.subscribe();
    // It was at 8:00 when this one was changed. Tried before the date is
    // kept, the change says that it is lost, and the deletion ends.
    let dates = [
        (SECOND - HOUR, Some("Standup outside")),
        (THIRD - HOUR, None),
    ];
    let dates = change_dates(&ctx, standup, &dates).await;
    for (date, lost) in dates.iter().zip([true, false]) {
        let row = event_row(&ctx, standup).await;
        let sent = super::super::calendars::change_occurrence(
            &ctx.calendar_db,
            &ctx.bus,
            &mock.place(),
            connection,
            &row,
            date,
        )
        .await;
        assert_eq!(sent.is_err(), lost, "{sent:?}");
    }
    // While an edit of the series waits here, as when it was moved here, the
    // change waits for that instead.
    let mut row = event_row(&ctx, standup).await;
    row.server_raw = row.ical_raw.clone();
    let sent = super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &dates[0],
    )
    .await;
    assert!(
        matches!(sent, Err(crate::error::CoreError::Offline)),
        "{sent:?}"
    );
    for kept in [true, false] {
        assert_eq!(keep_gone_dates(&ctx).await, kept);
        calendar_upload(&ctx, &mock, connection).await;
    }
    assert_eq!(
        overruled(&mut told),
        [(standup, Some("Standup".to_owned()), true)]
    );
    let copy = event_id(&ctx, "Standup outside (conflict copy)").await;
    let copy = event_row(&ctx, copy).await;
    assert_eq!(copy.event.starts_at, SECOND - HOUR);
    assert_eq!((copy.event.account_id, copy.event.calendar_id), (0, None));
    assert!(owed_mail(&ctx).await.is_empty());

    // One gone date doesn't hold back another of its series.
    let dates = [
        (SECOND - HOUR, Some("Lunch outside")),
        (THIRD, Some("Long lunch")),
    ];
    change_dates(&ctx, lunch, &dates).await;
    dates_failed(&ctx, lunch).await;
    calendar_sync(&ctx, &mock, connection).await;
    let given = (lunch, Some("Lunch".to_owned()), true);
    assert_eq!(overruled(&mut told), std::slice::from_ref(&given));
    let open = async || {
        ctx.calendar_db
            .read(move |conn| repo::actions::open_occurrences(conn, lunch))
            .await
            .unwrap()
            .len()
    };
    assert_eq!(open().await, 1);
    assert!(keep_gone_dates(&ctx).await);
    assert_eq!(overruled(&mut told), [given]);
    assert_eq!(open().await, 0);

    // In a read-only calendar a deletion of a date that is gone undoes
    // nothing, with a change of another gone one beside it.
    let dates = [(SECOND - HOUR, Some("Lunch inside")), (THIRD - HOUR, None)];
    change_dates(&ctx, lunch, &dates).await;
    dates_failed(&ctx, lunch).await;
    let mut read_only = jmap_calendar("work", "Work", 1);
    read_only["myRights"] = json!({"mayReadItems": true});
    calendars.lock().unwrap().put_calendar(read_only);
    calendar_sync(&ctx, &mock, connection).await;
    assert!(overruled(&mut told).is_empty());
    assert_eq!(open().await, 1);
    assert!(mock.calls("CalendarEvent/set").is_empty());
    mock.task.abort();
}

/// The changed dates of a series that its server destroyed stay on this
/// device, whether the server says so or a listing doesn't have it any more,
/// and so do those of one moved to a calendar that doesn't show here (#2059).
#[tokio::test]
async fn jmap_dates_of_a_destroyed_series_are_kept_on_this_device() {
    use crate::caldav::gone_dates;
    const SECOND: i64 = 1_798_444_800_000;
    const THIRD: i64 = 1_799_049_600_000;
    for way in ["destroyed", "listed", "moved"] {
        let (_dir, ctx, _config) = fixture().await;
        let mut event = calendar_event("e1", &["work"], "Standup");
        event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
        let mut hidden = writable_calendar("hidden", "Hidden", 2);
        hidden["isSubscribed"] = json!(false);
        let (server, calendars) = calendars_server(
            vec![writable_calendar("work", "Work", 1), hidden],
            vec![event.clone()],
        );
        let mock = server.start().await;
        let connection = calendars_offered(&ctx, &mock).await;
        calendar_sync(&ctx, &mock, connection).await;
        let standup = event_id(&ctx, "Standup").await;
        let dates = [(SECOND, Some("Standup outside")), (THIRD, None)];
        let dates = change_dates(&ctx, standup, &dates).await;
        if way == "moved" {
            event["calendarIds"] = json!({"hidden": true});
            calendars.lock().unwrap().put_event(event);
        } else {
            // The server doesn't have it, before its changes say so.
            let held = |event: &Value| event["id"] != "e1";
            calendars.lock().unwrap().events.retain(held);
            let sent = send_date(&ctx, &mock, connection, &dates[0]).await;
            assert_eq!(sent, Err(gone_dates::SERIES_GONE.to_owned()));
            // Once they do, the change waits for the pull.
            calendars.lock().unwrap().destroy_event("e1");
            let sent = send_date(&ctx, &mock, connection, &dates[0]).await;
            assert_eq!(sent, Err(crate::error::CoreError::Offline.to_string()));
        }
        if way == "listed" {
            ctx.calendar_db
                .write(move |conn| repo::jmap_calendars::set_event_state(conn, connection, None))
                .await
                .unwrap();
        }
        let mut told = ctx.bus.subscribe();
        for once in [true, false] {
            calendar_sync(&ctx, &mock, connection).await;
            let mut deleted = Vec::new();
            while let Ok(event) = told.try_recv() {
                if let crate::events::CoreEvent::ChangedSeriesDeleted { event_id, summary } = event
                {
                    deleted.push((event_id, summary));
                }
            }
            let expected = once.then(|| (standup, Some("Standup".to_owned())));
            assert_eq!(deleted, Vec::from_iter(expected), "{way}");
        }
        let (events, open) = ctx
            .calendar_db
            .read(move |conn| {
                let events = conn
                    .prepare("SELECT summary, starts_at FROM calendar_events")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<(String, i64)>>>()?;
                Ok((events, repo::actions::open_occurrences(conn, standup)?))
            })
            .await
            .unwrap();
        let copy = ("Standup outside (conflict copy)".to_owned(), SECOND);
        assert_eq!(events, [copy]);
        assert!(open.is_empty(), "{open:?}");
        mock.task.abort();
    }
}

/// Where the server has only single dates of a series left, as when someone
/// was taken off the series, a changed date says that it is lost.
#[tokio::test]
async fn jmap_dates_changed_say_so_when_only_single_dates_are_left() {
    const SECOND: i64 = 1_798_444_800_000;
    const THIRD: i64 = 1_799_049_600_000;
    let (_dir, ctx, _config) = fixture().await;
    let mut event = calendar_event("e1", &["work"], "Standup");
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    let work = writable_calendar("work", "Work", 1);
    let (server, calendars) = calendars_server(vec![work], vec![event]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let standup = event_id(&ctx, "Standup").await;
    let dates = [(SECOND, None), (THIRD, Some("Standup outside"))];
    let dates = change_dates(&ctx, standup, &dates).await;
    let mut single = calendar_event("o1", &["work"], "Standup");
    single["uid"] = json!("e1@calendar.example");
    single["start"] = json!("2026-12-28T09:00:00");
    single["recurrenceId"] = json!("2026-12-28T09:00:00");
    single["recurrenceIdTimeZone"] = json!("Europe/Madrid");
    calendars.lock().unwrap().destroy_event("e1");
    calendars.lock().unwrap().put_event(single);
    calendar_sync(&ctx, &mock, connection).await;
    let deleted = send_date(&ctx, &mock, connection, &dates[0]).await;
    assert_eq!(deleted, Ok(false));
    let changed = send_date(&ctx, &mock, connection, &dates[1]).await;
    let gone = crate::caldav::gone_dates::GONE;
    assert_eq!(changed, Err(gone.to_owned()));
    mock.task.abort();
}

/// What comes of a changed date as it goes up, with the error's words.
async fn send_date(
    ctx: &SyncCtx,
    mock: &Mock,
    connection: i64,
    date: &crate::caldav::task::QueuedOccurrence,
) -> std::result::Result<bool, String> {
    let row = event_row(ctx, date.event_id).await;
    super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        date,
    )
    .await
    .map_err(|error| error.to_string())
}

/// A date deleted and then changed again, once it was back, is a changed one.
#[tokio::test]
async fn jmap_dates_changed_after_their_deletion_failed_are_kept() {
    const SECOND: i64 = 1_798_444_800_000;
    let (_dir, ctx, _config) = fixture().await;
    let work = writable_calendar("work", "Work", 1);
    let mut event = calendar_event("e1", &["work"], "Standup");
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    let (server, calendars) = calendars_server(vec![work.clone()], vec![event]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let standup = event_id(&ctx, "Standup").await;
    change_dates(&ctx, standup, &[(SECOND, None)]).await;
    dates_failed(&ctx, standup).await;
    change_dates(&ctx, standup, &[(SECOND, Some("Standup outside"))]).await;
    dates_failed(&ctx, standup).await;
    // The server's copy, which has the date, came here since.
    let mut event = calendar_event("e1", &["work"], "Daily");
    event["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    calendars.lock().unwrap().put_event(event);
    let mut told = ctx.bus.subscribe();
    let mut read_only = work;
    read_only["myRights"] = json!({"mayReadItems": true});
    calendars.lock().unwrap().put_calendar(read_only);
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        overruled(&mut told),
        [(standup, Some("Daily".to_owned()), true)]
    );
    let copy = event_id(&ctx, "Daily (conflict copy)").await;
    let kept = event_row(&ctx, copy).await.ical_raw.unwrap();
    assert!(kept.contains("SUMMARY:Standup outside"), "{kept}");
    assert_eq!(told_in_settings(&ctx).await, None);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_events_made_in_a_calendar_turned_read_only_wait_for_it() {
    let (_dir, ctx, _config) = fixture().await;
    let work = writable_calendar("work", "Work", 1);
    let (server, calendars) = calendars_server(vec![work.clone()], Vec::new());
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = ctx
        .calendar_db
        .write(|conn| {
            let work = repo::caldav::default_calendar(conn, 1)?.unwrap();
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(work.id),
                "planning@this.device",
                "Planning",
                None,
                None,
                None,
                None,
                "me@test.dev",
                &[],
                1_797_840_000_000,
                1_797_843_600_000,
                false,
            )?;
            repo::calendar::mark_dirty(conn, id)?;
            Ok(id)
        })
        .await
        .unwrap();
    let mut read_only = work.clone();
    read_only["myRights"] = json!({"mayReadItems": true});
    calendars.lock().unwrap().put_calendar(read_only);
    // The sync that brings the change finds it out, and the next ones know
    // of no calendar that takes the event.
    for error in [
        Some("Could not upload an event to Work (the calendar is read-only)"),
        None,
    ] {
        let synced = calendar_upload(&ctx, &mock, connection).await;
        assert_eq!(synced.calendar_error.as_deref(), error);
        assert!(waits_to_go_up(&ctx, id).await);
    }
    assert!(mock.calls("CalendarEvent/set").is_empty());

    // Writable again, the calendar takes it at the sync after the one that
    // brings that, as an event is given its calendar before the sync.
    calendars.lock().unwrap().put_calendar(work);
    calendar_upload(&ctx, &mock, connection).await;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    assert!(!waits_to_go_up(&ctx, id).await);
    assert_eq!(calendars.lock().unwrap().events[0]["title"], "Planning");
    mock.task.abort();
}

#[tokio::test]
async fn jmap_uploads_wait_for_the_events_to_sync_and_refusals_show() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![calendar_event("e1", &["work"], "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = retitle(&ctx, "Standup", "Daily standup").await;
    // Refused once as if the events had changed, the change goes again
    // after a pull.
    calendars.lock().unwrap().mismatches = 1;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0]["update"], sets[1]["update"]);
    assert!(!waits_to_go_up(&ctx, id).await);

    // A change the server refuses waits, and shows in Settings until it
    // goes up.
    retitle(&ctx, "Daily standup", "Weekly standup").await;
    calendars.lock().unwrap().refuse =
        Some(json!({"type": "forbidden", "description": "Not today"}));
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(
        synced.calendar_error.as_deref(),
        Some("Could not upload an event to Work (Not today)")
    );
    assert!(waits_to_go_up(&ctx, id).await);
    calendars.lock().unwrap().refuse = None;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    assert!(!waits_to_go_up(&ctx, id).await);
    assert_eq!(
        calendars.lock().unwrap().events[0]["title"],
        "Weekly standup"
    );

    // A change that keeps meeting newer events waits for the next sync.
    retitle(&ctx, "Weekly standup", "Team standup").await;
    calendars.lock().unwrap().mismatches = 3;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(
        synced.calendar_error.as_deref(),
        Some("Could not upload events (the server's events kept changing)")
    );
    assert!(waits_to_go_up(&ctx, id).await);
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    assert!(!waits_to_go_up(&ctx, id).await);
    assert_eq!(calendars.lock().unwrap().events[0]["title"], "Team standup");
    mock.task.abort();
}

#[tokio::test]
async fn jmap_occurrences_change_on_their_own() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    let (_dir, ctx, _config) = fixture().await;
    let mut standup = calendar_event("e1", &["work"], "Standup");
    standup["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], vec![standup]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = event_id(&ctx, "Standup").await;
    let renamed = |occurrence: i64, title: &str| QueuedOccurrence {
        event_id: id,
        occurrence,
        change: Some(OccurrenceChange {
            summary: Some(title.to_owned()),
            ..OccurrenceChange::default()
        }),
        at: 1_797_000_000_000,
        schedule: false,
    };
    // The second week's, 28 December at 9:00 in Madrid.
    let row = event_row(&ctx, id).await;
    let changed = super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &renamed(1_798_444_800_000, "Moved standup"),
    )
    .await
    .unwrap();
    assert!(changed);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    // The server has no occurrences of its own yet, so they go up whole.
    assert_eq!(
        sets[0]["update"],
        json!({"e1": {"recurrenceOverrides": {
            "2026-12-28T09:00:00": {"title": "Moved standup"}
        }}})
    );
    assert!(sets[0]["ifInState"].is_string());
    assert_eq!(
        calendars.lock().unwrap().events[0]["recurrenceOverrides"]["2026-12-28T09:00:00"]["title"],
        "Moved standup"
    );
    let row = event_row(&ctx, id).await;
    assert!(row.ical_raw.unwrap().contains("SUMMARY:Moved standup"));
    assert!(!waits_to_go_up(&ctx, id).await);
    // Read back, the event tells the state the next change goes in, which
    // goes up as what it changes.
    let row = event_row(&ctx, id).await;
    let changed = super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &renamed(1_799_049_600_000, "Later standup"),
    )
    .await
    .unwrap();
    assert!(changed);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    assert_eq!(
        sets[1]["update"],
        json!({"e1": {"recurrenceOverrides/2027-01-04T09:00:00": {"title": "Later standup"}}})
    );
    // With the events changed since they synced, the next one waits for
    // the sync that brings them, as when the server is out of reach.
    calendars.lock().unwrap().drift();
    let row = event_row(&ctx, id).await;
    let waiting = super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &renamed(1_798_444_800_000, "Standup again"),
    )
    .await;
    assert!(matches!(waiting, Err(crate::error::CoreError::Offline)));
    assert_eq!(mock.calls("CalendarEvent/set").len(), 3);
    mock.task.abort();
}

/// A body JMAP couldn't download is released as failed, and the reader is
/// told, instead of loading until the message is opened again (#1116).
#[tokio::test]
async fn a_jmap_body_that_failed_to_download_says_so() {
    use crate::sync::body_failures::{BodyFailure, testing};
    // Without a password, the request fails before it reaches the server.
    let mut fixture = testing::refused("jmap", false).await;
    let requests = fixture.request();
    body_actor(fixture.ctx.clone(), fixture.config.clone(), requests).await;
    fixture.assert_failed(BodyFailure::Failed).await;
}

/// A JMAP server that can't be reached says to check the connection.
#[tokio::test]
async fn a_jmap_server_out_of_reach_says_to_check_the_connection() {
    use crate::sync::body_failures::{BodyFailure, testing};
    let mut fixture = testing::refused("jmap", true).await;
    let requests = fixture.request();
    body_actor(fixture.ctx.clone(), fixture.config.clone(), requests).await;
    fixture.assert_failed(BodyFailure::Unreachable).await;
}

/// A meeting the user organizes, made here as the app makes one in the
/// default calendar, inviting `guests`, which the server is to tell of it
/// when `server_schedules` (see [`crate::event_edit::server_schedules`]).
async fn meeting_here(
    ctx: &SyncCtx,
    title: &'static str,
    guests: &'static [&'static str],
    server_schedules: bool,
) -> i64 {
    ctx.calendar_db
        .write(move |conn| {
            let work = repo::caldav::default_calendar(conn, 1)?.unwrap();
            let attendees = guests
                .iter()
                .map(|email| crate::models::EventAttendee {
                    email: (*email).to_owned(),
                    name: None,
                    partstat: Some("NEEDS-ACTION".into()),
                    answered_at: None,
                    role: None,
                    cutype: None,
                })
                .collect::<Vec<_>>();
            let id = repo::calendar::insert_local(
                conn,
                1,
                Some(work.id),
                &format!("{}@this.device", title.to_ascii_lowercase()),
                title,
                None,
                None,
                None,
                None,
                "me@test.dev",
                &attendees,
                1_797_840_000_000,
                1_797_843_600_000,
                false,
            )?;
            repo::calendar::mark_dirty(conn, id)?;
            repo::calendar::note_server_schedules(conn, id, server_schedules, false)?;
            Ok(id)
        })
        .await
        .unwrap()
}

/// Notes whether the server is to tell the people of the meeting `id` of
/// the edit waiting to go up, as the app does when it is made.
async fn note_schedules(ctx: &SyncCtx, id: i64, server: bool) {
    ctx.calendar_db
        .write(move |conn| {
            repo::calendar::note_server_schedules(conn, id, server, false).map(|_| ())
        })
        .await
        .unwrap();
}

/// Deletes the meeting `id` here, as the app does, the server to tell its
/// people when `server_schedules`.
async fn delete_here(ctx: &SyncCtx, id: i64, server_schedules: bool) {
    ctx.calendar_db
        .write(move |conn| {
            repo::calendar::mark_deleted(conn, id)?;
            repo::calendar::note_server_schedules(conn, id, server_schedules, true).map(|_| ())
        })
        .await
        .unwrap();
}

/// The calendar mail this app owes, as queued (see
/// [`crate::calendar_mail`]).
async fn owed_mail(ctx: &SyncCtx) -> Vec<Value> {
    ctx.calendar_db
        .read(|conn| {
            let payloads = conn
                .prepare(
                    "SELECT payload FROM pending_actions
                     WHERE kind = 'calendar_mail' ORDER BY id",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(payloads
                .iter()
                .map(|payload| serde_json::from_str::<Value>(payload).unwrap())
                .collect())
        })
        .await
        .unwrap()
}

/// Whether the bus told that calendar mail is owed.
fn mail_owed_told(events: &mut tokio::sync::broadcast::Receiver<crate::events::CoreEvent>) -> bool {
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        told |= matches!(event, crate::events::CoreEvent::CalendarMailOwed);
    }
    told
}

#[tokio::test]
async fn jmap_meetings_go_up_for_the_server_to_tell_their_guests_as_decided() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    // A meeting the server is to tell its guests of, one this app tells
    // them of, and an event with no one to tell.
    let review = meeting_here(&ctx, "Review", &["guest@example.com"], true).await;
    let retro = meeting_here(&ctx, "Retro", &["guest@example.com"], false).await;
    let focus = meeting_here(&ctx, "Focus", &[], true).await;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(synced.calendar_error, None);
    // A call asks the server to send the scheduling messages of all its
    // changes or of none.
    let (mut scheduled, mut unscheduled) = (Vec::new(), Vec::new());
    for set in mock.calls("CalendarEvent/set") {
        let created = set["create"].as_object().unwrap().keys().cloned();
        if set["sendSchedulingMessages"].as_bool().unwrap() {
            scheduled.extend(created);
        } else {
            unscheduled.extend(created);
        }
    }
    unscheduled.sort();
    let mut apart = vec![format!("n{retro}"), format!("n{focus}")];
    apart.sort();
    assert_eq!(scheduled, [format!("n{review}")]);
    assert_eq!(unscheduled, apart);
    assert!(owed_mail(&ctx).await.is_empty());
    // Once a change is up, the next is decided anew.
    let row = event_row(&ctx, review).await;
    assert!(!row.server_schedules);
    let remote_id = row.caldav_href.unwrap();
    assert_eq!(
        calendars.lock().unwrap().events[0]["participants"]
            .as_object()
            .unwrap()
            .values()
            .filter(|participant| participant["calendarAddress"] == "mailto:guest@example.com")
            .count(),
        1
    );
    let sent = mock.calls("CalendarEvent/set").len();
    retitle(&ctx, "Review", "Design review").await;
    note_schedules(&ctx, review, true).await;
    calendar_upload(&ctx, &mock, connection).await;
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), sent + 1);
    assert_eq!(sets[sent]["sendSchedulingMessages"], json!(true));
    assert_eq!(sets[sent]["update"][&remote_id]["title"], "Design review");
    // A meeting's deletion too: the server cancels it.
    delete_here(&ctx, review, true).await;
    calendar_upload(&ctx, &mock, connection).await;
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), sent + 2);
    assert_eq!(sets[sent + 1]["destroy"], json!([remote_id]));
    assert_eq!(sets[sent + 1]["sendSchedulingMessages"], json!(true));
    mock.task.abort();
}

#[tokio::test]
async fn jmap_meetings_the_server_wont_tell_of_go_without_and_this_app_owes_the_mail() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    // As Stalwart's, when it has no way to reach a guest.
    calendars.lock().unwrap().refuse_scheduling = Some(json!({
        "type": "noSupportedScheduleMethods",
        "description": "No way to reach guest@example.com"
    }));
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let mut events = ctx.bus.subscribe();
    let review = meeting_here(&ctx, "Review", &["guest@example.com"], true).await;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    // The meeting goes up without the scheduling messages, and this app
    // owes its guests the invitation it would have sent them.
    assert_eq!(synced.calendar_error, None);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0]["sendSchedulingMessages"], json!(true));
    assert_eq!(sets[1]["sendSchedulingMessages"], json!(false));
    assert_eq!(sets[0]["create"], sets[1]["create"]);
    assert!(!waits_to_go_up(&ctx, review).await);
    let remote_id = event_row(&ctx, review).await.caldav_href.unwrap();
    assert_eq!(
        owed_mail(&ctx).await,
        [json!({"mail": "invitation", "eventId": review})]
    );
    assert!(mail_owed_told(&mut events));
    // An edit owes the updated invitation.
    retitle(&ctx, "Review", "Design review").await;
    note_schedules(&ctx, review, true).await;
    calendar_upload(&ctx, &mock, connection).await;
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 4);
    assert_eq!(sets[2]["sendSchedulingMessages"], json!(true));
    assert_eq!(sets[3]["sendSchedulingMessages"], json!(false));
    assert_eq!(sets[3]["update"][&remote_id]["title"], "Design review");
    assert_eq!(
        owed_mail(&ctx).await[1],
        json!({"mail": "update", "eventId": review})
    );
    assert!(mail_owed_told(&mut events));
    // A deletion owes the meeting's cancellation, as it was.
    delete_here(&ctx, review, true).await;
    calendar_upload(&ctx, &mock, connection).await;
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 6);
    assert_eq!(sets[4]["sendSchedulingMessages"], json!(true));
    assert_eq!(sets[5]["destroy"], json!([remote_id]));
    assert_eq!(sets[5]["sendSchedulingMessages"], json!(false));
    assert!(calendars.lock().unwrap().events.is_empty());
    let owed = owed_mail(&ctx).await;
    assert_eq!(owed.len(), 3);
    assert_eq!(owed[2]["mail"], "cancellation");
    assert_eq!(owed[2]["uid"], "review@this.device");
    assert_eq!(owed[2]["summary"], "Design review");
    assert_eq!(owed[2]["attendees"][0]["email"], "guest@example.com");
    assert!(mail_owed_told(&mut events));
    // A refusal for the change itself is the change's.
    calendars.lock().unwrap().refuse_scheduling = None;
    calendars.lock().unwrap().refuse = Some(json!({
        "type": "forbidden", "description": "The calendar is full"
    }));
    meeting_here(&ctx, "Retro", &["guest@example.com"], true).await;
    let synced = calendar_upload(&ctx, &mock, connection).await;
    assert_eq!(mock.calls("CalendarEvent/set").len(), 8);
    assert!(
        synced
            .calendar_error
            .is_some_and(|error| error.contains("The calendar is full"))
    );
    assert_eq!(owed_mail(&ctx).await.len(), 3);
    mock.task.abort();
}

/// A weekly meeting on the server that the user organizes, with a guest.
fn weekly_meeting(id: &str, title: &str) -> Value {
    let mut meeting = calendar_event(id, &["work"], title);
    meeting["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    meeting["organizerCalendarAddress"] = json!("mailto:me@test.dev");
    meeting["participants"] = json!({
        "me": {
            "@type": "Participant", "calendarAddress": "mailto:me@test.dev",
            "roles": {"owner": true, "attendee": true}, "participationStatus": "accepted"
        },
        "guest": {
            "@type": "Participant", "calendarAddress": "mailto:guest@example.com",
            "roles": {"attendee": true}, "participationStatus": "needs-action"
        }
    });
    meeting
}

#[tokio::test]
async fn jmap_occurrences_of_meetings_change_for_the_server_to_tell_as_decided() {
    use crate::caldav::task::{OccurrenceChange, QueuedOccurrence};
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![weekly_meeting("e1", "Standup")],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let id = event_id(&ctx, "Standup").await;
    let renamed = |occurrence: i64, title: &str, schedule: bool| QueuedOccurrence {
        event_id: id,
        occurrence,
        change: Some(OccurrenceChange {
            summary: Some(title.to_owned()),
            ..OccurrenceChange::default()
        }),
        at: 1_797_000_000_000,
        schedule,
    };
    // Mondays at 9:00 in Madrid, from 28 December.
    let weeks = [
        1_798_444_800_000,
        1_799_049_600_000,
        1_799_654_400_000,
        1_800_259_200_000,
    ];
    for (week, schedule) in [(weeks[0], true), (weeks[1], false)] {
        let row = event_row(&ctx, id).await;
        let changed = super::super::calendars::change_occurrence(
            &ctx.calendar_db,
            &ctx.bus,
            &mock.place(),
            connection,
            &row,
            &renamed(week, "Moved standup", schedule),
        )
        .await
        .unwrap();
        assert!(changed);
    }
    // The server tells the guests when that was decided.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    assert_eq!(sets[0]["sendSchedulingMessages"], json!(true));
    assert_eq!(sets[1]["sendSchedulingMessages"], json!(false));
    // Refused, the change goes without, and this app owes the guests the
    // occurrence's updated invitation.
    calendars.lock().unwrap().refuse_scheduling = Some(json!({"type": "forbidden"}));
    let mut events = ctx.bus.subscribe();
    let row = event_row(&ctx, id).await;
    let changed = super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &renamed(weeks[2], "Last standup", true),
    )
    .await
    .unwrap();
    assert!(changed);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 4);
    assert_eq!(sets[2]["sendSchedulingMessages"], json!(true));
    assert_eq!(sets[3]["sendSchedulingMessages"], json!(false));
    assert_eq!(sets[2]["update"], sets[3]["update"]);
    assert_eq!(
        calendars.lock().unwrap().events[0]["recurrenceOverrides"]["2027-01-11T09:00:00"]["title"],
        "Last standup"
    );
    assert_eq!(
        owed_mail(&ctx).await,
        [json!({"mail": "update", "eventId": id, "occurrence": weeks[2]})]
    );
    assert!(mail_owed_told(&mut events));
    // One taken out of the series owes nothing: this app sends no
    // cancellations.
    let row = event_row(&ctx, id).await;
    let excluded = QueuedOccurrence {
        change: None,
        ..renamed(weeks[3], "", true)
    };
    let changed = super::super::calendars::change_occurrence(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &excluded,
    )
    .await
    .unwrap();
    assert!(changed);
    assert_eq!(mock.calls("CalendarEvent/set").len(), 6);
    assert_eq!(owed_mail(&ctx).await.len(), 1);
    mock.task.abort();
}

/// An invitation on the server from boss@example.com to the user, who
/// hasn't answered it, whose server isn't its origin (draft section 5.9).
fn invitation(id: &str, title: &str) -> Value {
    let mut invitation = calendar_event(id, &["work"], title);
    invitation["isOrigin"] = json!(false);
    invitation["organizerCalendarAddress"] = json!("mailto:boss@example.com");
    invitation["participants"] = json!({
        "boss": {
            "@type": "Participant", "calendarAddress": "mailto:boss@example.com",
            "roles": {"owner": true, "attendee": true}, "participationStatus": "accepted"
        },
        "me": {
            "@type": "Participant", "calendarAddress": "mailto:me@test.dev",
            "roles": {"attendee": true}, "participationStatus": "needs-action",
            "expectReply": true
        }
    });
    invitation
}

#[tokio::test]
async fn jmap_answers_go_up_alone_for_the_server_to_tell_the_organizer() {
    use crate::caldav::task::QueuedAnswer;
    let (_dir, ctx, _config) = fixture().await;
    let mut weekly = invitation("e2", "Weekly sync");
    weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![invitation("e1", "Offsite"), weekly],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (offsite, weekly) = (
        event_id(&ctx, "Offsite").await,
        event_id(&ctx, "Weekly sync").await,
    );
    let answer = |event_id: i64, partstat: &str, occurrence: Option<i64>| QueuedAnswer {
        event_id,
        partstat: partstat.to_owned(),
        attendee: "me@test.dev".into(),
        comment: None,
        notify: true,
        meeting: None,
        calendar_id: None,
        occurrence,
        schedule: true,
        absent: false,
        mailed: false,
    };
    // The 28 December one, at 9:00 in Madrid.
    let week = 1_798_444_800_000;
    for queued in [
        answer(offsite, "ACCEPTED", None),
        answer(weekly, "DECLINED", Some(week)),
    ] {
        let row = event_row(&ctx, queued.event_id).await;
        super::super::calendars::answer(
            &ctx.calendar_db,
            &ctx.bus,
            &mock.place(),
            connection,
            &row,
            &queued,
        )
        .await
        .unwrap();
    }
    // Only the answers go up, each read back for the next to go in the
    // state it left, and the server tells the organizer.
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 2);
    for set in &sets {
        assert_eq!(set["sendSchedulingMessages"], json!(true));
        assert!(set["ifInState"].is_string());
    }
    assert_eq!(
        sets[0]["update"],
        json!({"e1": {"participants/me/participationStatus": "accepted"}})
    );
    let kept = calendars.lock().unwrap().events.clone();
    assert_eq!(
        kept[0]["participants"]["me"]["participationStatus"],
        "accepted"
    );
    let occurrence = &kept[1]["recurrenceOverrides"]["2026-12-28T09:00:00"];
    assert_eq!(
        occurrence["participants/me/participationStatus"], "declined",
        "{}",
        sets[1]["update"]
    );
    assert_eq!(
        kept[1]["participants"]["me"]["participationStatus"],
        "needs-action"
    );
    assert!(owed_mail(&ctx).await.is_empty());
    // Refused, an answer goes without, and this app owes the organizer the
    // reply.
    calendars.lock().unwrap().refuse_scheduling = Some(json!({"type": "forbidden"}));
    let queued = answer(offsite, "TENTATIVE", None);
    let row = event_row(&ctx, offsite).await;
    super::super::calendars::answer(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &queued,
    )
    .await
    .unwrap();
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 4);
    assert_eq!(sets[3]["sendSchedulingMessages"], json!(false));
    assert_eq!(
        sets[3]["update"],
        json!({"e1": {"participants/me/participationStatus": "tentative"}})
    );
    assert_eq!(
        owed_mail(&ctx).await,
        [serde_json::to_value(crate::calendar_mail::OwedMail::Reply(queued)).unwrap()]
    );
    // An answer kept from the organizer asks the server not to tell.
    let row = event_row(&ctx, offsite).await;
    super::super::calendars::answer(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &QueuedAnswer {
            schedule: false,
            ..answer(offsite, "DECLINED", None)
        },
    )
    .await
    .unwrap();
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 5);
    assert_eq!(sets[4]["sendSchedulingMessages"], json!(false));
    assert_eq!(owed_mail(&ctx).await.len(), 1);
    mock.task.abort();
}

/// An answer to a date that the organizer took out of its series leaves the
/// server's event as it is (#2185), unless the date is back there by now.
#[tokio::test]
async fn jmap_answers_to_dates_taken_out_of_their_series_do_not_put_them_back() {
    let (_dir, ctx, _config) = fixture().await;
    let mut weekly = invitation("e1", "Weekly sync");
    weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    weekly["recurrenceOverrides"] = json!({"2026-12-28T09:00:00": {"excluded": true}});
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], vec![weekly]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let before = calendars.lock().unwrap().events.clone();
    let id = event_id(&ctx, "Weekly sync").await;
    let answer = async |occurrence, absent| {
        let row = event_row(&ctx, id).await;
        let queued = crate::caldav::task::QueuedAnswer {
            event_id: id,
            partstat: "DECLINED".into(),
            attendee: "me@test.dev".into(),
            comment: None,
            notify: true,
            meeting: None,
            calendar_id: None,
            occurrence: Some(occurrence),
            schedule: true,
            absent,
            mailed: false,
        };
        super::super::calendars::answer(
            &ctx.calendar_db,
            &ctx.bus,
            &mock.place(),
            connection,
            &row,
            &queued,
        )
        .await
    };
    let sets = || mock.calls("CalendarEvent/set").len();
    let left = || calendars.lock().unwrap().events[0]["recurrenceOverrides"].clone();
    // Someone changes another event, which says nothing about this one.
    (calendars.lock().unwrap()).put_event(calendar_event("e2", &["work"], "Lunch"));
    // The second week's, which is gone, and the third week's.
    const SECOND: i64 = 1_798_444_800_000;
    assert!(!answer(SECOND, false).await.unwrap());
    assert_eq!(sets(), 0);
    assert_eq!(calendars.lock().unwrap().events[..1], before);
    calendar_sync(&ctx, &mock, connection).await;
    assert!(answer(1_799_049_600_000, false).await.unwrap());
    assert_eq!(sets(), 1);
    assert_eq!(left()["2026-12-28T09:00:00"], json!({"excluded": true}));

    // The second week's is back there, which shows here after a sync, also
    // for an answer given while it was missing here.
    let out = calendars.lock().unwrap().events[0].clone();
    let mut back = out.clone();
    let dates = back["recurrenceOverrides"].as_object_mut().unwrap();
    dates.remove("2026-12-28T09:00:00").unwrap();
    for (absent, before) in [(false, 1), (true, 2)] {
        calendars.lock().unwrap().put_event(out.clone());
        calendar_sync(&ctx, &mock, connection).await;
        assert!(!answer(SECOND, absent).await.unwrap(), "absent: {absent}");
        calendars.lock().unwrap().put_event(back.clone());
        let early = answer(SECOND, absent).await;
        assert!(
            matches!(early, Err(CoreError::Offline)),
            "absent: {absent} {early:?}"
        );
        assert_eq!(sets(), before);
        calendar_sync(&ctx, &mock, connection).await;
        assert!(answer(SECOND, absent).await.unwrap());
        assert_eq!(sets(), before + 1);
    }
    mock.task.abort();
}

/// Tells the mock's server that a reminder of `occurrence` of the event
/// `id` (0 when it doesn't repeat) was dismissed at `at`, or snoozed until
/// `until`, as the account's calendar task does. Whether its copy changed.
async fn acknowledged_there(
    ctx: &SyncCtx,
    mock: &Mock,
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
    super::super::calendars::acknowledge(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        &queued,
    )
    .await
    .unwrap()
}

/// Has the mock's server remind of the event `id` `minutes` before it
/// starts, as the account's calendar task does. Whether its copy reminds
/// so now.
async fn reminds_there(
    ctx: &SyncCtx,
    mock: &Mock,
    connection: i64,
    id: i64,
    minutes: &[i64],
) -> bool {
    let row = event_row(ctx, id).await;
    super::super::calendars::remind(
        &ctx.calendar_db,
        &ctx.bus,
        &mock.place(),
        connection,
        &row,
        minutes,
    )
    .await
    .unwrap()
}

fn display_alert(offset: &str) -> Value {
    json!({
        "@type": "Alert", "action": "display",
        "trigger": {"@type": "OffsetTrigger", "relativeTo": "start", "offset": offset}
    })
}

/// The server's copy of its event `id`.
fn kept_event(calendars: &std::sync::Mutex<MockCalendars>, id: &str) -> Value {
    let calendars = calendars.lock().unwrap();
    let event = calendars.events.iter().find(|event| event["id"] == id);
    event.unwrap().clone()
}

#[tokio::test]
async fn jmap_reminders_dismissed_or_snoozed_here_go_up_as_the_users_own() {
    let (_dir, ctx, _config) = fixture().await;
    let mut review = calendar_event("e1", &["work"], "Review");
    review["alerts"] = json!({"a1": display_alert("-PT15M")});
    let mut weekly = calendar_event("e2", &["work"], "Weekly sync");
    weekly["alerts"] = json!({"w1": display_alert("-PT15M")});
    weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    let (server, calendars) = calendars_server(
        vec![writable_calendar("work", "Work", 1)],
        vec![review, weekly],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let (review, weekly) = (
        event_id(&ctx, "Review").await,
        event_id(&ctx, "Weekly sync").await,
    );
    // Its reminder went off at 08:45 in Madrid, 07:45 UTC, on 21 December.
    let minute = 60_000;
    let dismissed = 1_797_839_160_000;
    assert!(acknowledged_there(&ctx, &mock, connection, review, (0, dismissed, None)).await);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0]["sendSchedulingMessages"], json!(false));
    assert!(sets[0]["ifInState"].is_string());
    assert_eq!(
        kept_event(&calendars, "e1")["alerts"]["a1"]["acknowledged"],
        "2026-12-21T07:46:00Z"
    );
    // Read back: the copy here has it.
    let copy = event_row(&ctx, review).await.ical_raw.unwrap();
    assert!(copy.contains("ACKNOWLEDGED:20261221T074600Z"), "{copy}");
    // A dismissal from before that one has nothing to tell.
    assert!(
        !acknowledged_there(
            &ctx,
            &mock,
            connection,
            review,
            (0, dismissed - minute, None)
        )
        .await
    );
    assert_eq!(mock.calls("CalendarEvent/set").len(), 1);

    // Snoozed for five minutes: dismissed, and an alert that snoozes it
    // brings it back then (draft section 6.3).
    let snoozed = dismissed + minute;
    let again = snoozed + 5 * minute;
    assert!(acknowledged_there(&ctx, &mock, connection, review, (0, snoozed, Some(again))).await);
    let alerts = kept_event(&calendars, "e1")["alerts"].clone();
    assert_eq!(alerts["a1"]["acknowledged"], "2026-12-21T07:47:00Z");
    let snoozes: Vec<_> = alerts
        .as_object()
        .unwrap()
        .iter()
        .filter(|(id, _)| id.as_str() != "a1")
        .map(|(_, alert)| alert.clone())
        .collect();
    assert_eq!(snoozes.len(), 1, "{alerts}");
    assert_eq!(
        snoozes[0]["trigger"],
        json!({"@type": "AbsoluteTrigger", "when": "2026-12-21T07:52:00Z"})
    );
    assert_eq!(
        snoozes[0]["relatedTo"]["a1"]["relation"],
        json!({"snooze": true})
    );
    let copy = event_row(&ctx, review).await.ical_raw.unwrap();
    assert!(copy.contains("RELATED-TO;RELTYPE=SNOOZE:"), "{copy}");
    // Dismissed once it came back: the snooze goes.
    let done = again + minute;
    assert!(acknowledged_there(&ctx, &mock, connection, review, (0, done, None)).await);
    assert_eq!(
        kept_event(&calendars, "e1")["alerts"],
        json!({"a1": {
            "@type": "Alert", "action": "display", "acknowledged": "2026-12-21T07:53:00Z",
            "trigger": {"@type": "OffsetTrigger", "relativeTo": "start", "offset": "-PT15M"}
        }})
    );

    // An occurrence's reminder is dismissed on the series, which gets no
    // override for it (draft section 6.2).
    let week = 1_798_444_800_000;
    let on_the_day = week - 14 * minute;
    assert!(acknowledged_there(&ctx, &mock, connection, weekly, (week, on_the_day, None)).await);
    let kept = kept_event(&calendars, "e2");
    assert_eq!(kept["alerts"]["w1"]["acknowledged"], "2026-12-28T07:46:00Z");
    assert!(kept.get("recurrenceOverrides").is_none(), "{kept}");

    // A server that won't take it leaves it on this device.
    calendars.lock().unwrap().refuse = Some(json!({"type": "forbidden"}));
    assert!(!acknowledged_there(&ctx, &mock, connection, review, (0, done + minute, None)).await);
    calendars.lock().unwrap().refuse = None;
    mock.task.abort();
}

#[tokio::test]
async fn jmap_reminders_change_where_the_user_may_change_what_is_theirs() {
    let (_dir, ctx, _config) = fixture().await;
    let mut review = calendar_event("e1", &["shared"], "Review");
    review["alerts"] = json!({"a1": display_alert("-PT15M")});
    let mut shared = jmap_calendar("shared", "Shared", 1);
    shared["myRights"]["mayUpdatePrivate"] = json!(true);
    let (server, calendars) = calendars_server(vec![shared.clone()], vec![review]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let review = event_id(&ctx, "Review").await;
    let changeable = || async {
        ctx.calendar_db
            .read(move |conn| {
                let row = repo::calendar::sync_row_for(conn, review)?.unwrap();
                let calendar =
                    repo::caldav::get_calendar(conn, row.event.calendar_id.unwrap())?.unwrap();
                Ok((
                    calendar.read_only,
                    repo::jmap_calendars::reminders_changeable(conn, &calendar)?,
                ))
            })
            .await
            .unwrap()
    };
    // A calendar shared read-only, where the user may still change what is
    // theirs alone (draft section 4).
    assert_eq!(changeable().await, (true, true));
    let dismissed = 1_797_839_160_000;
    assert!(acknowledged_there(&ctx, &mock, connection, review, (0, dismissed, None)).await);
    assert!(reminds_there(&ctx, &mock, connection, review, &[30]).await);
    let kept = kept_event(&calendars, "e1");
    let offsets: Vec<_> = kept["alerts"]
        .as_object()
        .unwrap()
        .values()
        .map(|alert| alert["trigger"]["offset"].clone())
        .collect();
    assert_eq!(offsets, [json!("-PT30M")], "{kept}");
    assert_eq!(mock.calls("CalendarEvent/set").len(), 2);

    // Where they may not, it all stays on this device.
    shared["myRights"]["mayUpdatePrivate"] = json!(false);
    calendars.lock().unwrap().put_calendar(shared);
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(changeable().await, (true, false));
    assert!(
        !acknowledged_there(
            &ctx,
            &mock,
            connection,
            review,
            (0, dismissed + 60_000, None)
        )
        .await
    );
    assert!(!reminds_there(&ctx, &mock, connection, review, &[5]).await);
    assert_eq!(mock.calls("CalendarEvent/set").len(), 2);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_reminders_chosen_here_replace_the_calendars_defaults() {
    let (_dir, ctx, _config) = fixture().await;
    let mut work = writable_calendar("work", "Work", 1);
    work["defaultAlertsWithTime"] = json!({"d1": display_alert("-PT10M")});
    let mut review = calendar_event("e1", &["work"], "Review");
    review["useDefaultAlerts"] = json!(true);
    let (server, calendars) = calendars_server(vec![work], vec![review]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let review = event_id(&ctx, "Review").await;
    // The calendar's default reminds here.
    let copy = event_row(&ctx, review).await.ical_raw.unwrap();
    assert!(copy.contains(":-PT10M"), "{copy}");

    // Dismissed, the default alert goes into the event's own to say so,
    // and the event still takes the defaults (draft section 6.2).
    let dismissed = 1_797_839_160_000 + 5 * 60_000;
    assert!(acknowledged_there(&ctx, &mock, connection, review, (0, dismissed, None)).await);
    let kept = kept_event(&calendars, "e1");
    assert_eq!(kept["useDefaultAlerts"], json!(true));
    assert_eq!(kept["alerts"]["d1"]["acknowledged"], "2026-12-21T07:51:00Z");

    // Reminders chosen here are the event's own from then on.
    assert!(reminds_there(&ctx, &mock, connection, review, &[30, 5]).await);
    let kept = kept_event(&calendars, "e1");
    assert_eq!(kept["useDefaultAlerts"], json!(false));
    let mut offsets: Vec<_> = kept["alerts"]
        .as_object()
        .unwrap()
        .values()
        .map(|alert| alert["trigger"]["offset"].as_str().unwrap().to_owned())
        .collect();
    offsets.sort();
    assert_eq!(offsets, ["-PT30M", "-PT5M"], "{kept}");
    let copy = event_row(&ctx, review).await.ical_raw.unwrap();
    assert!(!copy.contains(":-PT10M"), "{copy}");
    // Chosen again, they are there already.
    let sets = mock.calls("CalendarEvent/set").len();
    assert!(reminds_there(&ctx, &mock, connection, review, &[5, 30]).await);
    assert_eq!(mock.calls("CalendarEvent/set").len(), sets);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_reminders_chosen_for_a_series_leave_its_occurrences_alone() {
    let (_dir, ctx, _config) = fixture().await;
    let mut weekly = calendar_event("e1", &["work"], "Weekly sync");
    weekly["recurrenceRule"] = json!({"@type": "RecurrenceRule", "frequency": "weekly"});
    weekly["alerts"] = json!({"a1": display_alert("-PT15M")});
    // The occurrence of 28 December moved to 11:00.
    let moved = json!({"2026-12-28T09:00:00": {"start": "2026-12-28T11:00:00"}});
    weekly["recurrenceOverrides"] = moved.clone();
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], vec![weekly]);
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let weekly = event_id(&ctx, "Weekly sync").await;
    assert!(reminds_there(&ctx, &mock, connection, weekly, &[30]).await);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(sets.len(), 1);
    let kept = kept_event(&calendars, "e1");
    let offsets: Vec<_> = kept["alerts"]
        .as_object()
        .unwrap()
        .values()
        .map(|alert| alert["trigger"]["offset"].clone())
        .collect();
    assert_eq!(offsets, [json!("-PT30M")], "{kept}");
    assert_eq!(kept["recurrenceOverrides"], moved, "{}", sets[0]["update"]);
    // The old alert went, so the moved occurrence went along as it was
    // (see `alerts::occurrences_along`).
    let along =
        |set: &Value| set["update"]["e1"]["recurrenceOverrides/2026-12-28T09:00:00"].clone();
    assert_eq!(along(&sets[0]), moved["2026-12-28T09:00:00"]);

    // The first one, at 09:00 in Madrid, snoozed at 08:36 until 08:41: an
    // alert comes, and nothing goes.
    let (first, minute) = (1_797_840_000_000, 60_000);
    let snoozed = first - 24 * minute;
    let until = snoozed + 5 * minute;
    assert!(
        acknowledged_there(
            &ctx,
            &mock,
            connection,
            weekly,
            (first, snoozed, Some(until))
        )
        .await
    );
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(along(&sets[1]), Value::Null, "{}", sets[1]["update"]);
    // Dismissed once it came back, the snooze goes, and the occurrence
    // goes along again.
    let done = until + minute;
    assert!(acknowledged_there(&ctx, &mock, connection, weekly, (first, done, None)).await);
    let sets = mock.calls("CalendarEvent/set");
    assert_eq!(along(&sets[2]), moved["2026-12-28T09:00:00"]);
    let kept = kept_event(&calendars, "e1");
    assert_eq!(kept["alerts"].as_object().unwrap().len(), 1, "{kept}");
    assert_eq!(kept["recurrenceOverrides"], moved);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_scheduling_is_for_the_users_mailto_identities() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    calendars.lock().unwrap().identities = Some(vec![
        json!({"id": "i1", "name": "Me", "calendarAddress": "mailto:Me@Test.dev", "isDefault": true}),
        json!({"id": "i2", "name": "", "calendarAddress": " MAILTO:alias@test.dev ", "isDefault": false}),
        json!({"id": "i3", "name": "", "calendarAddress": "https://test.dev/me", "isDefault": false}),
        json!({"id": "i4", "name": "", "calendarAddress": "mailto:me@test.dev", "isDefault": false}),
    ]);
    let mock = server.start().await;
    calendars_offered(&ctx, &mock).await;
    let scheduling = super::super::calendars::scheduling(&mock.place())
        .await
        .unwrap();
    assert!(scheduling.auto_schedule);
    assert_eq!(scheduling.addresses, ["alias@test.dev", "me@test.dev"]);
    let gets = mock.calls("ParticipantIdentity/get");
    assert_eq!(gets.len(), 1);
    assert_eq!(gets[0]["ids"], Value::Null);
    // A server that keeps no identities schedules for no one.
    for identities in [Some(Vec::new()), None] {
        calendars.lock().unwrap().identities = identities;
        let scheduling = super::super::calendars::scheduling(&mock.place())
            .await
            .unwrap();
        assert!(!scheduling.auto_schedule);
        assert!(scheduling.addresses.is_empty());
    }
    mock.task.abort();
}

/// Whom the server schedules for comes with every sync of its calendars, and
/// is stored when it changed: a server that starts to schedule for the user
/// invites the guests of their next meeting, and one that stops leaves them
/// to this app's mail.
#[tokio::test]
async fn jmap_calendar_syncs_follow_whom_the_server_schedules_for() {
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) =
        calendars_server(vec![writable_calendar("work", "Work", 1)], Vec::new());
    calendars.lock().unwrap().identities = Some(Vec::new());
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    let kept = || async {
        ctx.calendar_db
            .read(move |conn| repo::caldav::scheduling(conn, connection))
            .await
            .unwrap()
            .map(|(scheduling, checked_at)| {
                assert_eq!(scheduling.auto_schedule, !scheduling.addresses.is_empty());
                (scheduling.addresses, checked_at)
            })
    };
    // The first sync lists everything, and the next ones ask for changes.
    calendar_sync(&ctx, &mock, connection).await;
    let requests = mock.calls("request").len();
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(mock.calls("request").len(), requests + 1, "in one request");
    let gets = mock.calls("ParticipantIdentity/get");
    assert_eq!(gets.last().unwrap()["ids"], Value::Null);
    assert_eq!(kept().await.unwrap().0, Vec::<String>::new());

    let me = json!({"id": "i1", "name": "Me", "calendarAddress": "mailto:me@test.dev"});
    calendars.lock().unwrap().identities = Some(vec![me]);
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(kept().await.unwrap().0, ["me@test.dev"]);

    // As it was, nothing is stored.
    ctx.calendar_db
        .write(move |conn| {
            conn.execute(
                "UPDATE calendar_connections SET schedule_checked_at = 5 WHERE id = ?1",
                [connection],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(kept().await, Some((vec!["me@test.dev".to_owned()], 5)));

    calendars.lock().unwrap().identities = Some(Vec::new());
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(kept().await.unwrap().0, Vec::<String>::new());
    mock.task.abort();
}

/// A calendar the user may write events in and delete, as their own.
fn own_calendar(id: &str, name: &str, order: u64) -> Value {
    let mut calendar = jmap_calendar(id, name, order);
    calendar["myRights"] = json!({
        "mayReadItems": true, "mayWriteAll": true, "mayWriteOwn": true,
        "mayUpdatePrivate": true, "mayDelete": true
    });
    calendar
}

/// The calendars of the mock's server as the account's settings list them.
async fn managed_calendars(ctx: &SyncCtx, mock: &Mock) -> crate::models::JmapCalendars {
    let listing =
        super::super::calendars::Listing::read(&ctx.db, &ctx.calendar_db, 1, &mock.connected);
    let listing = listing.await.unwrap();
    listing.managed(&ctx.calendar_db, 1).await.unwrap()
}

/// Makes `change` to the calendars of the mock's server as the account's
/// settings do: whether the calendars here changed, and the calendars then.
async fn change_calendars(
    ctx: &SyncCtx,
    mock: &Mock,
    change: crate::models::CalendarChange,
) -> crate::error::Result<(bool, crate::models::JmapCalendars)> {
    change_calendars_of(ctx, mock, None, change).await
}

/// Makes `change` to the calendars of the account `sharer` on the mock's
/// server, which its owner shares with the user, or to the account's own.
async fn change_calendars_of(
    ctx: &SyncCtx,
    mock: &Mock,
    sharer: Option<&str>,
    change: crate::models::CalendarChange,
) -> crate::error::Result<(bool, crate::models::JmapCalendars)> {
    let (db, calendar_db) = (&ctx.db, &ctx.calendar_db);
    let c = &mock.connected;
    let changed = super::super::calendars::Listing::changed(db, calendar_db, 1, c, sharer, change);
    let (changed, listing) = changed.await?;
    Ok((changed, listing.managed(calendar_db, 1).await?))
}

fn calendar_names(calendars: &crate::models::JmapCalendars) -> Vec<&str> {
    calendars
        .calendars
        .iter()
        .map(|calendar| calendar.name.as_str())
        .collect()
}

fn calendar_named<'a>(
    calendars: &'a crate::models::JmapCalendars,
    name: &str,
) -> &'a crate::models::JmapCalendar {
    calendars
        .calendars
        .iter()
        .find(|calendar| calendar.name == name)
        .unwrap()
}

/// The calendars of `connection` here, by name: their names, colors, and
/// whether new events go to them.
async fn calendars_here(ctx: &SyncCtx, connection: i64) -> Vec<(String, Option<String>, bool)> {
    let mut here = ctx
        .calendar_db
        .read(move |conn| repo::caldav::connection_calendars(conn, connection))
        .await
        .unwrap()
        .into_iter()
        .map(|calendar| {
            let name = calendar.display_name.unwrap_or_default();
            (name, calendar.color, calendar.is_default)
        })
        .collect::<Vec<_>>();
    here.sort();
    here
}

fn here(name: &str, color: Option<&str>, is_default: bool) -> (String, Option<String>, bool) {
    (name.to_owned(), color.map(str::to_owned), is_default)
}

#[tokio::test]
async fn jmap_calendars_list_as_the_server_has_them() {
    let (_dir, ctx, _config) = fixture().await;
    let mut personal = own_calendar("personal", "Personal", 1);
    personal["color"] = json!("#E87924");
    let mut team = own_calendar("team", "Team", 2);
    team["shareWith"] = json!({"p2": {"mayReadItems": true}});
    let mut holidays = jmap_calendar("holidays", "holidays", 0);
    holidays["isSubscribed"] = json!(false);
    holidays["color"] = json!("purple");
    let (server, calendars) = calendars_server(vec![team, personal, holidays], Vec::new());
    calendars.lock().unwrap().may_not_create = true;
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    let listed = managed_calendars(&ctx, &mock).await;
    // By their order, then by name in any case.
    assert_eq!(calendar_names(&listed), ["holidays", "Personal", "Team"]);
    assert!(!listed.may_create && listed.has_default);
    // One that doesn't sync here has the server's color.
    let holidays = calendar_named(&listed, "holidays");
    assert!(!holidays.is_subscribed && !holidays.may_write && !holidays.may_delete);
    assert_eq!(holidays.calendar_id, None);
    assert_eq!(holidays.color.as_deref(), Some("#800080"));
    // Those that sync are as they show here.
    let personal = calendar_named(&listed, "Personal");
    assert!(personal.is_default && personal.is_subscribed && !personal.shared);
    assert!(personal.may_write && personal.may_delete);
    assert!(personal.calendar_id.is_some());
    assert_eq!(personal.color.as_deref(), Some("#e87924"));
    let team = calendar_named(&listed, "Team");
    assert!(team.shared && !team.is_default && team.color.is_none());
    mock.task.abort();
}

/// A server that predates `isDefault` has no default for the user to
/// choose.
#[tokio::test]
async fn jmap_calendars_may_have_no_default() {
    let (_dir, ctx, _config) = fixture().await;
    let mut personal = own_calendar("personal", "Personal", 1);
    personal.as_object_mut().unwrap().remove("isDefault");
    let (server, _calendars) = calendars_server(vec![personal], Vec::new());
    let mock = server.start().await;
    let listed = managed_calendars(&ctx, &mock).await;
    assert!(listed.may_create && !listed.has_default);
    assert!(!calendar_named(&listed, "Personal").is_default);
    mock.task.abort();
}

#[tokio::test]
async fn jmap_calendar_changes_go_to_the_server_and_events_follow() {
    use crate::models::CalendarChange::*;
    let (_dir, ctx, _config) = fixture().await;
    let (server, calendars) = calendars_server(
        vec![
            own_calendar("personal", "Personal", 1),
            own_calendar("team", "Team", 2),
        ],
        vec![
            calendar_event("e1", &["personal"], "Dentist"),
            calendar_event("e2", &["team"], "Standup"),
            calendar_event("e3", &["personal", "team"], "Review"),
        ],
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    let sync = || calendar_sync(&ctx, &mock, connection);
    sync().await;

    // A new calendar syncs here.
    let create = Create {
        name: "Clients".into(),
    };
    let (changed, listed) = change_calendars(&ctx, &mock, create).await.unwrap();
    assert!(!changed);
    assert_eq!(calendar_names(&listed), ["Clients", "Personal", "Team"]);
    let clients = calendar_named(&listed, "Clients");
    assert!(clients.is_subscribed && !clients.is_default && clients.may_write);
    assert_eq!(clients.calendar_id, None);
    assert_eq!(
        mock.calls("Calendar/set")[0]["create"]["calendar"]["name"],
        "Clients"
    );
    sync().await;
    let listed = managed_calendars(&ctx, &mock).await;
    assert!(calendar_named(&listed, "Clients").calendar_id.is_some());

    // Renamed, its events show under its new name.
    let rename = Rename {
        id: "team".into(),
        name: "Team A".into(),
    };
    change_calendars(&ctx, &mock, rename).await.unwrap();
    sync().await;
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[
            ("Dentist", "Personal"),
            ("Review", "Personal"),
            ("Standup", "Team A")
        ])
    );

    // A color and a default the server took show here at once. A server
    // may keep its default, as it does for a calendar it doesn't have, and
    // says nothing then.
    let recolor = Recolor {
        id: "team".into(),
        color: "#8b5cf6".into(),
    };
    let (changed, listed) = change_calendars(&ctx, &mock, recolor).await.unwrap();
    assert!(changed);
    assert_eq!(
        calendar_named(&listed, "Team A").color.as_deref(),
        Some("#8b5cf6")
    );
    let (changed, listed) = change_calendars(&ctx, &mock, MakeDefault { id: "team".into() })
        .await
        .unwrap();
    assert!(changed);
    assert!(calendar_named(&listed, "Team A").is_default);
    assert!(!calendar_named(&listed, "Personal").is_default);
    let (changed, kept) = change_calendars(&ctx, &mock, MakeDefault { id: "gone".into() })
        .await
        .unwrap();
    assert!(!changed);
    assert_eq!(kept, listed);
    let chosen = [
        here("Clients", None, false),
        here("Personal", None, false),
        here("Team A", Some("#8b5cf6"), true),
    ];
    assert_eq!(calendars_here(&ctx, connection).await, chosen);
    {
        let server = calendars.lock().unwrap();
        let team = server
            .calendars
            .iter()
            .find(|calendar| calendar["id"] == "team");
        assert_eq!(team.unwrap()["color"], "#8b5cf6");
    }
    // The sync that follows finds them as they are.
    sync().await;
    assert_eq!(calendars_here(&ctx, connection).await, chosen);

    // Unsubscribed, its events stay on the server, but for those in
    // another calendar, and new events go to another one here. Subscribed
    // again, they come back.
    let hidden = Subscribe {
        id: "team".into(),
        subscribed: false,
    };
    let (_, listed) = change_calendars(&ctx, &mock, hidden).await.unwrap();
    assert!(!calendar_named(&listed, "Team A").is_subscribed);
    sync().await;
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Dentist", "Personal"), ("Review", "Personal")])
    );
    assert_eq!(
        calendars_here(&ctx, connection).await,
        [here("Clients", None, false), here("Personal", None, true)]
    );
    let shown = Subscribe {
        id: "team".into(),
        subscribed: true,
    };
    change_calendars(&ctx, &mock, shown).await.unwrap();
    sync().await;
    assert_eq!(shown_events(&ctx).await.len(), 3);

    // Deleted with the events that were only in it.
    let (_, listed) = change_calendars(&ctx, &mock, Delete { id: "team".into() })
        .await
        .unwrap();
    assert_eq!(calendar_names(&listed), ["Clients", "Personal"]);
    let set = mock.calls("Calendar/set");
    assert_eq!(set.last().unwrap()["onDestroyRemoveEvents"], true);
    sync().await;
    assert_eq!(
        shown_events(&ctx).await,
        showing(&[("Dentist", "Personal"), ("Review", "Personal")])
    );

    // A change the server refuses says why, and changes nothing here.
    calendars.lock().unwrap().refuse_calendars =
        Some(json!({"type": "forbidden", "description": "Not yours to change"}));
    let rename = Rename {
        id: "personal".into(),
        name: "Mine".into(),
    };
    let error = change_calendars(&ctx, &mock, rename).await.unwrap_err();
    assert!(error.to_string().contains("Not yours to change"), "{error}");
    // Settings tells a refusal apart, to say it plainly.
    assert!(matches!(error, CoreError::JmapRefused(_)), "{error:?}");
    assert_eq!(
        calendars_here(&ctx, connection).await,
        [here("Clients", None, false), here("Personal", None, true)]
    );
    // But a color stays on this device, and the server's no longer replaces
    // it. One of a calendar that isn't here has nowhere to stay.
    let recolor = |id: &str| Recolor {
        id: id.into(),
        color: "#26a269".into(),
    };
    let (changed, listed) = change_calendars(&ctx, &mock, recolor("personal"))
        .await
        .unwrap();
    assert!(changed);
    let kept = [
        here("Clients", None, false),
        here("Personal", Some("#26a269"), true),
    ];
    assert_eq!(calendars_here(&ctx, connection).await, kept);
    assert_eq!(
        calendar_named(&listed, "Personal").color.as_deref(),
        Some("#26a269")
    );
    let mut personal = own_calendar("personal", "Personal", 1);
    personal["color"] = json!("#e87924");
    calendars.lock().unwrap().put_calendar(personal);
    sync().await;
    assert_eq!(calendars_here(&ctx, connection).await, kept);
    let error = change_calendars(&ctx, &mock, recolor("elsewhere"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Not yours to change"), "{error}");
    calendars.lock().unwrap().refuse_calendars = Some(json!({"type": "forbidden"}));
    let create = Create {
        name: "More".into(),
    };
    let error = change_calendars(&ctx, &mock, create).await.unwrap_err();
    assert!(
        error.to_string().contains("refused the change: forbidden"),
        "{error}"
    );
    assert!(matches!(error, CoreError::JmapRefused(_)), "{error:?}");
    // Cyrus keeps the user subscribed to their own calendars.
    calendars.lock().unwrap().refuse_calendars =
        Some(json!({"type": "invalidProperties", "properties": ["isSubscribed"]}));
    let hidden = Subscribe {
        id: "personal".into(),
        subscribed: false,
    };
    let error = change_calendars(&ctx, &mock, hidden).await.unwrap_err();
    assert!(
        error.to_string().contains("always keeps it synced"),
        "{error}"
    );
    assert!(matches!(error, CoreError::Jmap(_)), "{error:?}");
    mock.task.abort();
}

/// The color and the default the user chose for a calendar on another
/// device show here too. A color that this device alone has, such as one a
/// switch from CalDAV kept, stays.
#[tokio::test]
async fn jmap_calendar_colors_and_defaults_chosen_elsewhere_follow() {
    let (_dir, ctx, _config) = fixture().await;
    let mut team = own_calendar("team", "Team", 2);
    team["color"] = json!("#3478f6");
    let (server, calendars) = calendars_server(
        vec![own_calendar("personal", "Personal", 1), team.clone()],
        Vec::new(),
    );
    let mock = server.start().await;
    let connection = calendars_offered(&ctx, &mock).await;
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        calendars_here(&ctx, connection).await,
        [
            here("Personal", None, true),
            here("Team", Some("#3478f6"), false)
        ]
    );
    ctx.calendar_db
        .write(move |conn| {
            let personal = repo::caldav::connection_calendars(conn, connection)?
                .into_iter()
                .find(|calendar| calendar.url == "personal")
                .unwrap();
            repo::caldav::set_calendar_color(conn, personal.id, "#e87924", true)
        })
        .await
        .unwrap();
    {
        let mut server = calendars.lock().unwrap();
        let mut personal = own_calendar("personal", "Mine", 1);
        personal["isDefault"] = json!(false);
        personal["color"] = json!("#8b5cf6");
        server.put_calendar(personal);
        team["isDefault"] = json!(true);
        team["color"] = json!("#26A269");
        server.put_calendar(team.clone());
    }
    assert!(calendar_sync(&ctx, &mock, connection).await.changed);
    assert_eq!(
        calendars_here(&ctx, connection).await,
        [
            here("Mine", Some("#e87924"), false),
            here("Team", Some("#26a269"), true)
        ]
    );
    // So is a calendar made the default before it came here.
    {
        let mut server = calendars.lock().unwrap();
        team["isDefault"] = json!(false);
        server.put_calendar(team);
        let mut trips = own_calendar("trips", "Trips", 3);
        trips["isDefault"] = json!(true);
        server.put_calendar(trips);
    }
    calendar_sync(&ctx, &mock, connection).await;
    assert_eq!(
        calendars_here(&ctx, connection).await,
        [
            here("Mine", Some("#e87924"), false),
            here("Team", Some("#26a269"), false),
            here("Trips", None, true)
        ]
    );
    mock.task.abort();
}

#[path = "calendar_live_tests.rs"]
mod calendar_live_tests;

#[path = "changes_tests.rs"]
mod changes_tests;
#[path = "draft_tests.rs"]
mod draft_tests;
#[path = "filing_tests.rs"]
mod filing_tests;
#[path = "mail_live_tests.rs"]
mod mail_live_tests;
#[path = "mute_tests.rs"]
mod mute_tests;
#[path = "others_calendars_tests.rs"]
mod others_calendars_tests;
#[path = "refused_tests.rs"]
mod refused_tests;
#[path = "rights_tests.rs"]
mod rights_tests;
#[path = "sends_tests.rs"]
mod sends_tests;
#[path = "shared_mailbox_tests.rs"]
mod shared_mailbox_tests;
#[path = "shares_tests.rs"]
mod shares_tests;

/// A move out of Trash that waits for its next try doesn't hold Empty Trash
/// back, which leaves that message alone and deletes the others (#1336).
#[tokio::test]
async fn empty_trash_leaves_mail_whose_move_out_of_trash_waits() {
    let trashed = |id: &str| {
        let mut email = email(id, id);
        email["mailboxIds"] = json!({"trash-remote": true});
        email
    };
    let (_dir, ctx, config) = fixture().await;
    let (moved, emptied) = ctx
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role, jmap_id)
                 VALUES (7, 1, 'Trash', 'trash', 'trash-remote')",
                [],
            )?;
            // Back in the Inbox here already.
            let (thread, message) =
                crate::db::testutil::seed_message(conn, "sender@mail.example", "Kept", false);
            repo::messages::set_jmap_remote(conn, message, "kept", None)?;
            conn.execute(
                "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 1)",
                [message],
            )?;
            let payload = json!({"srcFolderId": 7, "targetFolderId": 1});
            let moved = repo::actions::enqueue(
                conn,
                1,
                "move",
                Some(message),
                Some(thread),
                &payload,
                None,
            )?;
            let payload = json!({"folderId": 7});
            let emptied =
                repo::actions::enqueue(conn, 1, "empty_trash", None, None, &payload, None)?;
            Ok((moved, emptied))
        })
        .await
        .unwrap();
    let refusing = MockJmap {
        emails: vec![trashed("kept"), trashed("old")],
        refuse_updates: true,
        ..MockJmap::default()
    }
    .start()
    .await;
    while execute_actions(&ctx, &config, &refusing.connected)
        .await
        .unwrap()
    {}
    assert_eq!(action(&ctx, moved).await.0, "pending");
    assert_eq!(action(&ctx, emptied).await.0, "done");
    assert_eq!(destroyed(&refusing), [json!("old")]);
}

const JAPANESE: &str =
    "お世話になっております。一月分の請求書をお送りしますので、ご確認をお願いいたします。";

/// An email in ISO-2022-JP without saying so, which its server couldn't
/// decode: it leaves U+FFFD in place of the letters.
fn undecoded(id: &str, at: chrono::DateTime<chrono::Utc>) -> Value {
    let mut email = with_bodies(
        received(email(id, &format!("thread-{id}")), at),
        "\u{fffd}\u{fffd}\u{fffd}",
        None,
    );
    email["bodyValues"]["10"]["isEncodingProblem"] = json!(true);
    email
}

/// Where the server couldn't decode a text, the part's own bytes say it (RFC
/// 8621, section 4.1.4). They are fetched for new mail, and for older mail
/// once it's opened.
#[tokio::test]
async fn text_the_server_could_not_decode_is_read_from_its_own_bytes() {
    let (_dir, ctx, config) = fixture().await;
    let bytes = encoding_rs::ISO_2022_JP.encode(JAPANESE).0.into_owned();
    let bytes: &'static str = String::leak(String::from_utf8(bytes).unwrap());
    let now = chrono::Utc::now();
    let mock = MockJmap {
        emails: vec![
            undecoded("email-new", now - chrono::Duration::minutes(1)),
            undecoded("email-old", now - chrono::Duration::days(3)),
        ],
        max_objects_in_get: 500,
        blobs: vec![("text-blob", bytes)],
        ..MockJmap::default()
    }
    .start()
    .await;
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert!(download_once(&ctx, &config, &mock.connected).await);

    // The new one alone, and only its text, not the whole message.
    assert_eq!(*mock.downloads.lock().unwrap(), ["text-blob"]);
    let texts: Vec<_> = stored_bodies(&ctx)
        .await
        .into_iter()
        .map(|(id, _, text, _, _)| (id, text.unwrap_or_default().trim().to_owned()))
        .collect();
    assert_eq!(
        texts,
        [
            ("email-new".to_owned(), JAPANESE.to_owned()),
            (
                "email-old".to_owned(),
                "\u{fffd}\u{fffd}\u{fffd}".to_owned()
            ),
        ]
    );
    let (new, old) = (
        message_with(&ctx, "email-new").await.id,
        message_with(&ctx, "email-old").await.id,
    );
    let waiting = ctx
        .db
        .read(move |conn| {
            Ok([
                repo::messages::body_to_read_again(conn, new)?.is_some(),
                repo::messages::body_to_read_again(conn, old)?.is_some(),
            ])
        })
        .await
        .unwrap();
    assert_eq!(waiting, [false, true]);
    mock.task.abort();
}

/// A draft goes back into Drafts as itself: only its mailboxes change, so it
/// keeps `$draft` (RFC 8621 section 4.1.1).
#[tokio::test]
async fn a_draft_goes_back_into_drafts_as_itself() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let inbox = repo::folders::by_jmap_role(&tx, 1, roles::INBOX)?.unwrap();
            let drafts = repo::folders::by_jmap_role(&tx, 1, roles::DRAFTS)?.unwrap();
            repo::gmail::set_message_folders(&tx, draft, &[inbox.id])?;
            repo::messages::set_uid_and_folder(&tx, draft, inbox.id, None)?;
            let params = ActionParams {
                target_folder_id: Some(drafts.id),
                source_folder_id: Some(inbox.id),
                ..Default::default()
            };
            let only = [draft];
            crate::apply_thread_action_in(&tx, 40, Some(&only), ActionKind::Move, Some(&params))?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(mock.calls("Email/import").is_empty());
    assert!(destroyed(&mock).is_empty());
    assert_eq!(
        mock.calls("Email/set")[0]["update"]["E1"],
        json!({"mailboxIds/drafts-remote": true, "mailboxIds/inbox-remote": null})
    );
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::DRAFTS)
    );
}
