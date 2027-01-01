//! The Exchange worker against a fake mailbox (#809).

use super::*;
use crate::accounts::credentials::{CredentialStoreHandle, DevelopmentFileCredentialStore};
use crate::config::Paths;
use crate::db::Db;
use crate::exchange::test_mailbox::{Item as Mail, Mailbox, NOTIFY_READ, ROOT, SUBMITTED, ago};
use crate::exchange::test_server::{Answer, CERT, FakeExchange, Setup};
use crate::models::{
    AccountSettings, ActionKind, ActionParams, AuthKind, CheckInterval, ConnectionSecurity,
    MailConnectionSettings, MailHistory, Provider,
};
use crate::sync::outage::{A_LONG_TIME, at_this_moment};
use rusqlite::functions::FunctionFlags;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

#[path = "exchange_changes_tests.rs"]
mod exchange_changes_tests;
#[path = "exchange_undo_tests.rs"]
mod exchange_undo_tests;
#[path = "graph_tests.rs"]
mod graph_tests;

pub(super) struct Fixture<T = FakeExchange> {
    _dir: tempfile::TempDir,
    pub(super) _server: T,
    pub(super) ctx: SyncCtx,
    pub(super) config: AccountConfig,
    session: Session,
    live_since: i64,
    counted: HashSet<i64>,
    events: broadcast::Receiver<CoreEvent>,
}

fn context() -> (tempfile::TempDir, SyncCtx) {
    let dir = tempfile::tempdir().unwrap();
    let credentials: CredentialStoreHandle = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let ctx = SyncCtx::for_tests(
        Db::open(&dir.path().join("mail.db")).unwrap(),
        Db::open_calendar(&dir.path().join("calendar.db")).unwrap(),
        Arc::new(Paths::for_tests(dir.path())),
        credentials,
    );
    (dir, ctx)
}

pub(super) async fn fixture(mailbox: &Mailbox) -> Fixture {
    fixture_with(mailbox, MailHistory::All).await
}

async fn fixture_with(mailbox: &Mailbox, history: MailHistory) -> Fixture {
    fixture_answering(mailbox.answer(), history).await
}

async fn fixture_answering(answer: Answer, history: MailHistory) -> Fixture {
    let server = FakeExchange::start(Setup {
        answer,
        ..Setup::ntlm()
    })
    .await;
    let (dir, ctx) = context();
    let mut settings = AccountSettings::new(MailConnectionSettings {
        trusted_certificate_pem: CERT.into(),
        ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
    });
    settings.mail_history = history;
    let url = server.url();
    let config = ctx
        .db
        .write(move |conn| {
            let account_id = repo::accounts::insert(
                conn,
                &repo::accounts::NewAccount {
                    email: "ana@example.com",
                    display_name: Some("Ana"),
                    avatar_url: None,
                    provider: Provider::Generic,
                    auth_kind: AuthKind::Password,
                    mail_protocol: MailProtocol::Exchange,
                    username: "EXAMPLE\\ana",
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: &url,
                    incoming_host: "",
                    incoming_port: 0,
                    smtp_host: "",
                    smtp_port: 0,
                },
                &settings,
            )?;
            Ok(repo::accounts::get_config(conn, account_id)?.unwrap())
        })
        .await
        .unwrap();
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "s3cret".into(),
    )
    .await
    .unwrap();
    let session = Session {
        client: super::Mailbox::open(&ctx, &config).await.unwrap(),
        folders: None,
        rounds: HashMap::new(),
        alone: false,
        waited: None,
        values: Values::default(),
    };
    let events = ctx.bus.subscribe();
    Fixture {
        _dir: dir,
        _server: server,
        live_since: ingest::live_since(now_ms()),
        ctx,
        config,
        session,
        counted: HashSet::new(),
        events,
    }
}

/// A message as the tests compare them: its folder's path, its subject,
/// whether it's read and whether it's starred.
pub(super) type Kept = (String, String, bool, bool);

pub(super) fn kept(path: &str, subject: &str, read: bool, starred: bool) -> Kept {
    (path.into(), subject.into(), read, starred)
}

impl<T> Fixture<T> {
    async fn pass(&mut self) -> Pass {
        self.pass_checking(&HashSet::new()).await
    }

    async fn pass_checking(&mut self, checks: &HashSet<i64>) -> Pass {
        self.pass_of(&Scope::Everything, checks).await
    }

    /// A pass of what `scope` covers.
    async fn pass_of(&mut self, scope: &Scope, checks: &HashSet<i64>) -> Pass {
        sync_mail(
            &self.ctx,
            &self.config,
            &mut self.session,
            None,
            scope,
            self.live_since,
            checks,
            &mut self.counted,
        )
        .await
        .unwrap()
    }

    /// The account's folders as (path, role), by path.
    async fn folders(&self) -> Vec<(String, Option<String>)> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT path, role FROM folders WHERE account_id = ?1 ORDER BY path",
                )?;
                Ok(statement
                    .query_map([account_id], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    async fn folder_id(&self, path: &str) -> i64 {
        let (account_id, path) = (self.config.id, path.to_owned());
        self.ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT id FROM folders WHERE account_id = ?1 AND path = ?2",
                    params![account_id, path],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The account's messages, by folder and subject.
    pub(super) async fn messages(&self) -> Vec<Kept> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT f.path, m.subject, m.is_read, m.is_starred FROM messages m
                     JOIN folders f ON f.id = m.folder_id
                     WHERE m.account_id = ?1 ORDER BY f.path, m.subject",
                )?;
                Ok(statement
                    .query_map([account_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    /// The row of the message `ews_id` on the server.
    async fn message_id(&self, ews_id: &str) -> Option<i64> {
        let (account_id, ews_id) = (self.config.id, ews_id.to_owned());
        self.ctx
            .db
            .read(move |conn| repo::ews::message(conn, account_id, &ews_id))
            .await
            .unwrap()
            .map(|message| message.id)
    }

    /// The unread count the server gave a folder, and how many of those
    /// messages are only on the server.
    async fn unread_on_server(&self, path: &str) -> (Option<i64>, Option<i64>) {
        let folder_id = self.folder_id(path).await;
        self.ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT server_unseen, server_only_unseen FROM folders WHERE id = ?1",
                    [folder_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap()
    }

    /// The events since the last call.
    fn events(&mut self) -> Vec<CoreEvent> {
        let mut events = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            events.push(event);
        }
        events
    }

    /// The threads the events since the last call announced as new mail.
    fn announced(&mut self) -> Vec<i64> {
        self.events()
            .into_iter()
            .flat_map(|event| match event {
                CoreEvent::MailNew { thread_ids, .. } => thread_ids,
                _ => Vec::new(),
            })
            .collect()
    }

    async fn thread_of(&self, message_id: i64) -> i64 {
        self.ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT thread_id FROM messages WHERE id = ?1",
                    [message_id],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The user writes the draft `id` on this device.
    async fn write_draft(&self, id: i64, subject: &'static str) {
        self.ctx
            .db
            .write(move |conn| {
                conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [id])?;
                conn.execute(
                    "UPDATE messages SET subject = ?2 WHERE id = ?1",
                    params![id, subject],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Takes `kind` on the message `message_id` as the user does: here at
    /// once, and queued for the server.
    async fn act(&self, message_id: i64, kind: ActionKind, folder: Option<i64>) {
        let thread_id = self.thread_of(message_id).await;
        self.ctx
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let params = ActionParams {
                    target_folder_id: folder,
                    ..Default::default()
                };
                crate::apply_thread_action_in(
                    &tx,
                    thread_id,
                    Some(&[message_id]),
                    kind,
                    folder.is_some().then_some(&params),
                )?;
                tx.commit()?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// The draft `id`, written on here as `here`, is a draft of this device
    /// alone, beside the server's, which says `there`.
    async fn has_both_drafts(&self, id: i64, here: &'static str, there: &'static str) {
        let drafts = self.ctx.db.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, subject, ews_id IS NOT NULL FROM messages WHERE is_draft = 1",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(i64, String, bool)>>>()?)
        });
        let drafts = drafts.await.unwrap();
        assert_eq!(drafts.len(), 2, "{drafts:?}");
        assert!(drafts.contains(&(id, here.into(), false)), "{drafts:?}");
        assert!(
            drafts
                .iter()
                .any(|draft| draft.0 != id && draft.1 == there && draft.2),
            "{drafts:?}"
        );
    }

    /// Carries out the queued work, as the worker does around each pass.
    async fn actions(&self) {
        match run_actions(&self.ctx, &self.config, &self.session.client, &mut false).await {
            Ok(()) | Err(CoreError::Network(_)) => {}
            Err(error) => panic!("{error:?}"),
        }
    }

    /// Takes back the last action, and returns whether that worked here.
    async fn undo(&self) -> bool {
        let undone = self.ctx.db.write(|conn| {
            let last = "SELECT MAX(id) FROM pending_actions WHERE kind <> 'empty_trash'";
            let last = conn.query_row(last, [], |row| row.get(0))?;
            Ok(crate::revert_actions(conn, &[last])?.any)
        });
        undone.await.unwrap()
    }

    /// Carries out the queued work over `client`, and takes back the move in it
    /// once the worker has that in hand, before any answer comes.
    async fn undo_meanwhile(&self, client: &super::Mailbox) -> Result<bool> {
        let work = async {
            let mut misplaced = false;
            run_actions(&self.ctx, &self.config, client, &mut misplaced).await?;
            Ok::<_, CoreError>(misplaced)
        };
        let mut work = std::pin::pin!(work);
        self.has_one_in_hand(work.as_mut()).await;
        assert!(self.undo().await);
        work.await
    }

    /// Goes on with `work` until it has a queued action in hand.
    async fn has_one_in_hand(&self, mut work: Pin<&mut impl Future>) {
        let (claimed, mut in_hand) = mpsc::unbounded_channel();
        let (go_on, held) = std::sync::mpsc::channel::<()>();
        // The database stands still as the worker claims the action, so that
        // the worker gets no further until this has heard of it.
        let hold = self.ctx.db.write(|conn| {
            let flags = FunctionFlags::SQLITE_UTF8;
            conn.create_scalar_function("hold", 0, flags, move |_| {
                let _ = claimed.send(());
                let _ = held.recv();
                Ok(0)
            })?;
            Ok(conn.execute_batch(
                "CREATE TEMP TRIGGER IF NOT EXISTS claimed AFTER UPDATE OF state ON pending_actions
                 WHEN NEW.state = 'inflight' BEGIN SELECT hold(); END",
            )?)
        });
        hold.await.unwrap();
        tokio::select! {
            _ = &mut work => panic!("the worker had nothing in hand"),
            _ = in_hand.recv() => {}
        }
        // From here on nothing is held. The worker only goes on while it is
        // polled, so what the test does next comes first.
        drop(go_on);
        // The claim is committed when this returns.
        self.ctx.db.write(|_| Ok(())).await.unwrap();
    }

    /// The user sends the draft `id`.
    async fn send_draft(&self, id: i64) {
        let thread_id = self.thread_of(id).await;
        let account_id = self.config.id;
        let queued = self.ctx.db.write(move |conn| {
            conn.execute(
                "UPDATE messages SET from_addr = 'ana@example.com', body_state = 'cached',
                                     to_json = '[{\"name\":\"Jo\",\"email\":\"jo@example.com\"}]'
                 WHERE id = ?1",
                [id],
            )?;
            conn.execute(
                "INSERT OR REPLACE INTO message_bodies (message_id, text_body) VALUES (?1, 'Hi Jo')",
                [id],
            )?;
            let payload = serde_json::json!({ "draftId": id });
            let thread_id = Some(thread_id);
            repo::actions::enqueue(conn, account_id, "send", Some(id), thread_id, &payload, None)
        });
        queued.await.unwrap();
    }

    /// Carries out the queued sends, as the submission worker does. Returns
    /// how many it got to.
    async fn sends(&self) -> usize {
        let sent = crate::queue::execute_due_sends(&self.ctx, &self.config);
        sent.await.unwrap().processed
    }

    /// Sends a draft whose move to Drafts is queued, while that goes out. Or
    /// the move comes due while the draft is being sent.
    async fn send_beside_the_move(&self, id: i64, move_first: bool) {
        if move_first {
            self.send_draft(id).await;
            let mut moves = std::pin::pin!(self.actions());
            self.has_one_in_hand(moves.as_mut()).await;
            self.sends().await;
            moves.await;
        } else {
            self.moves_wait_until(Some(now_ms() + 3_600_000)).await;
            self.send_draft(id).await;
            let mut sends = std::pin::pin!(self.sends());
            self.has_one_in_hand(sends.as_mut()).await;
            self.moves_wait_until(None).await;
            self.actions().await;
            sends.await;
        }
        // The workers wake each other.
        self.sends().await;
        self.actions().await;
        let left = self.unfinished().await;
        let left = left.iter().filter(|(_, state, _)| state != "cancelled");
        assert_eq!(left.count(), 0);
    }

    /// Lets the waiting moves go out only from `at` on.
    async fn moves_wait_until(&self, at: Option<i64>) {
        let write = self.ctx.db.write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET not_before = ?1
                 WHERE kind = 'move' AND state = 'pending'",
                [at],
            )?;
            Ok(())
        });
        write.await.unwrap();
    }

    /// The queued work not done, as (kind, state, error).
    async fn unfinished(&self) -> Vec<(String, String, Option<String>)> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT kind, state, last_error FROM pending_actions
                     WHERE account_id = ?1 AND state <> 'done' ORDER BY id",
                )?;
                Ok(statement
                    .query_map([account_id], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    /// How often each action that waits was tried, and when it comes due.
    async fn waiting(&self) -> Vec<(i64, i64)> {
        self.ctx
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT attempts, COALESCE(not_before, 0) FROM pending_actions
                     WHERE state = 'pending' ORDER BY id",
                )?;
                Ok(statement
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    /// Carries out what waits for its next try at once.
    async fn try_again(&self) {
        self.ctx
            .db
            .write(|conn| {
                conn.execute(
                    "UPDATE pending_actions SET not_before = NULL WHERE state = 'pending'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        self.actions().await;
    }

    /// The subjects of the messages whose read receipts wait for the
    /// user's answer.
    async fn receipts_waiting(&self) -> Vec<String> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT subject FROM messages
                     WHERE account_id = ?1 AND receipt_to IS NOT NULL AND receipt_handled = 0
                     ORDER BY subject",
                )?;
                Ok(statement
                    .query_map([account_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    async fn download_ahead(&self) -> bool {
        one_ahead(&self.ctx, &self.config, &self.session.client)
            .await
            .unwrap()
    }

    /// The body state and stored file of the message `ews_id`.
    async fn body(&self, ews_id: &str) -> (String, Option<String>) {
        let message_id = self.message_id(ews_id).await.unwrap();
        self.ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT body_state, raw_path FROM messages WHERE id = ?1",
                    [message_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap()
    }
}

/// Operations of the requests after the first `from`.
fn since(mailbox: &Mailbox, from: usize) -> Vec<String> {
    mailbox.operations()[from..].to_vec()
}

#[tokio::test]
async fn a_first_sync_keeps_the_folders_that_hold_mail_and_their_mail() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_folder("f-2026", "f-projects", "2026");
    // Outlook's reports, hidden folders, and folders of other things.
    mailbox.add_folder("f-issues", ROOT, "Sync Issues");
    mailbox.name("syncissues", "f-issues");
    mailbox.add_folder("f-conflicts", "f-issues", "Conflicts");
    mailbox.add_folder("f-hidden", ROOT, "Conversation Action Settings");
    mailbox.change_folder("f-hidden", |folder| folder.hidden = true);
    mailbox.add_folder_as("f-notes", "f-projects", "Notes", "Folder", "IPF.StickyNote");
    mailbox.add_folder_as(
        "f-contacts",
        ROOT,
        "Contacts",
        "ContactsFolder",
        "IPF.Contact",
    );
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(3)));
    mailbox.add_item(Mail {
        is_read: true,
        flagged: true,
        ..Mail::message("m-2", "f-inbox", "Lunch", &ago(2))
    });
    mailbox.add_item(Mail::message("m-3", "f-2026", "Budget", &ago(5)));
    mailbox.add_item(Mail::message(
        "m-4",
        "f-conflicts",
        "Conflict report",
        &ago(5),
    ));
    mailbox.add_item(Mail {
        element: "CalendarItem",
        is_read: true,
        ..Mail::message("c-1", "f-2026", "Standup", &ago(1))
    });
    let mut fixture = fixture(&mailbox).await;

    let pass = fixture.pass().await;
    assert!(pass.inbox_current && !pass.more, "{pass:?}");
    let role = |role: &str| Some(role.to_owned());
    assert_eq!(
        fixture.folders().await,
        vec![
            ("Deleted Items".into(), role(roles::TRASH)),
            ("Drafts".into(), role(roles::DRAFTS)),
            ("Inbox".into(), role(roles::INBOX)),
            ("Junk Email".into(), role(roles::SPAM)),
            ("Projects".into(), None),
            ("Projects / 2026".into(), None),
            ("Sent Items".into(), role(roles::SENT)),
        ]
    );
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Lunch", true, true),
            kept("Inbox", "Quarterly plan", false, false),
            kept("Projects / 2026", "Budget", false, false),
        ]
    );
    assert_eq!(fixture.unread_on_server("Inbox").await, (Some(1), Some(0)));
    assert_eq!(
        fixture.unread_on_server("Projects / 2026").await,
        (Some(1), Some(0))
    );
    // Mail from before the worker started is caught up on silently.
    assert!(fixture.announced().is_empty());

    // With nothing changed, a pass asks for the folders' values and for
    // changes alone.
    let before = mailbox.operations().len();
    let pass = fixture.pass().await;
    assert!(pass.inbox_current && !pass.more, "{pass:?}");
    let mut expected = vec!["SyncFolderHierarchy".to_owned(), "GetFolder".to_owned()];
    expected.extend(std::iter::repeat_n("SyncFolderItems".to_owned(), 7));
    assert_eq!(since(&mailbox, before), expected);
}

#[tokio::test]
async fn changes_on_the_server_reach_the_folders_and_their_mail() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_folder("f-2026", "f-projects", "2026");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(3)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Lunch", &ago(2)));
    mailbox.add_item(Mail::message("m-3", "f-inbox", "Budget", &ago(5)));
    mailbox.add_item(Mail::message("m-4", "f-inbox", "Offsite", &ago(4)));
    mailbox.add_item(Mail::message("m-5", "f-inbox", "Old news", &ago(6)));
    mailbox.add_item(Mail::message("m-6", "f-2026", "Invoices", &ago(6)));
    mailbox.add_item(Mail {
        is_draft: true,
        is_read: true,
        ..Mail::message("d-1", "f-drafts", "Notes for Ana", &ago(1))
    });
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let projects = fixture.folder_id("Projects").await;
    let draft = fixture.message_id("d-1").await.unwrap();
    let lunch = fixture.message_id("m-2").await.unwrap();

    mailbox.set_read("m-1", true);
    mailbox.change_item("m-2", |item| item.flagged = true);
    mailbox.delete_item("m-3");
    // A move gives the message a new id in the folder it went to.
    mailbox.move_item("m-4", "f-projects", "m-4b");
    // Deleted Items can take a message keeping its id.
    mailbox.relocate_item("m-5", "f-deleted");
    // A draft edited on another device.
    mailbox.change_item("d-1", |item| {
        item.subject = "Notes for Ana, edited".into();
        item.mime = item.mime.replace("Notes for Ana", "Notes for Ana, edited");
    });
    mailbox.change_folder("f-projects", |folder| folder.name = "Work".into());
    mailbox.delete_folder("f-2026");
    mailbox.add_item(Mail::message("m-7", "f-inbox", "Just in", &ago(0)));
    fixture.events();

    let pass = fixture.pass().await;
    assert!(pass.inbox_current && !pass.more, "{pass:?}");
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Deleted Items", "Old news", false, false),
            kept("Drafts", "Notes for Ana, edited", true, false),
            kept("Inbox", "Just in", false, false),
            kept("Inbox", "Lunch", false, true),
            kept("Inbox", "Quarterly plan", true, false),
            kept("Work", "Offsite", false, false),
        ]
    );
    // The folder renamed keeps its row, and the message its own.
    assert_eq!(fixture.folder_id("Work").await, projects);
    assert!(
        !fixture
            .folders()
            .await
            .iter()
            .any(|(path, _)| path.contains("2026"))
    );
    assert_eq!(fixture.message_id("m-2").await, Some(lunch));
    // The draft came again whole.
    assert_ne!(fixture.message_id("d-1").await, Some(draft));
    // Only the mail that arrived while the worker ran is new.
    let just_in = fixture.message_id("m-7").await.unwrap();
    assert_eq!(fixture.announced(), vec![fixture.thread_of(just_in).await]);
}

/// The folders that a pass asked for the changes of.
fn asked(mailbox: &Mailbox, from: usize) -> usize {
    let operations = since(mailbox, from);
    let of_folders = operations.iter().filter(|it| *it == "SyncFolderItems");
    of_folders.count()
}

/// A mailbox with two folders of mail, and an account whose last two checks
/// asked about every folder.
async fn checked_twice() -> (Mailbox, Fixture) {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Lunch", &ago(2)));
    mailbox.add_item(Mail::message("m-2", "f-projects", "Budget", &ago(3)));
    mailbox.add_item(Mail::message("m-3", "f-projects", "Plans", &ago(4)));
    mailbox.set_read("m-3", true);
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    fixture.pass().await;
    (mailbox, fixture)
}

/// The check between those of every folder, with the folders events named.
fn check(named: &[&str]) -> Scope {
    Scope::Check(Changes {
        folders: named.iter().map(|id| (*id).to_owned()).collect(),
        tree: false,
    })
}

/// Two questions tell that there is no news, whatever the number of folders,
/// and a folder with news gets one of its own.
#[tokio::test]
async fn a_check_asks_only_about_folders_that_changed() {
    let (mailbox, mut fixture) = checked_twice().await;
    let before = mailbox.operations().len();
    let writes = fixture.ctx.db.writes();
    let pass = fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert!(pass.inbox_complete && !pass.more, "{pass:?}");
    assert_eq!(
        since(&mailbox, before),
        ["SyncFolderHierarchy", "GetFolder"]
    );
    assert!(!writes.has_changed().unwrap());

    for (change, seen) in [
        ("new", ("Projects", "Late", false, false)),
        ("read", ("Projects", "Budget", true, false)),
        ("flag", ("Projects", "Plans", true, true)),
    ] {
        match change {
            "new" => mailbox.add_item(Mail::message("m-4", "f-projects", "Late", &ago(0))),
            // This moves the count of unread messages only.
            "read" => mailbox.set_read("m-2", true),
            _ => mailbox.change_item("m-3", |item| item.flagged = true),
        }
        let before = mailbox.operations().len();
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
        assert_eq!(asked(&mailbox, before), 1, "{change}");
        let (path, subject, read, starred) = seen;
        let messages = fixture.messages().await;
        assert!(
            messages.contains(&kept(path, subject, read, starred)),
            "{change} {messages:?}"
        );
        // Its values are new, so it is asked about once more.
        let before = mailbox.operations().len();
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
        assert_eq!(asked(&mailbox, before), 1, "{change}");
    }
    mailbox.delete_item("m-3");
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert!(fixture.message_id("m-3").await.is_none());
}

/// One message read and another unread leave every value as it was. An event
/// tells of it. Without one a check of every folder does, and from then on
/// each check asks about all of them.
#[tokio::test]
async fn a_change_the_values_do_not_tell_of_is_found() {
    for told in [true, false] {
        let (mailbox, mut fixture) = checked_twice().await;
        mailbox.set_read("m-2", true);
        mailbox.set_read("m-3", false);
        let unseen = [
            kept("Projects", "Budget", false, false),
            kept("Projects", "Plans", true, false),
        ];
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
        assert_eq!(fixture.messages().await[1..], unseen);
        if told {
            fixture
                .pass_of(&check(&["f-projects"]), &HashSet::new())
                .await;
        } else {
            fixture.pass().await;
        }
        let seen = [
            kept("Projects", "Budget", true, false),
            kept("Projects", "Plans", false, false),
        ];
        assert_eq!(fixture.messages().await[1..], seen, "{told}");
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
        let before = mailbox.operations().len();
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
        let folders = fixture.folders().await.len();
        assert_eq!(asked(&mailbox, before), if told { 0 } else { folders });
    }
}

/// Mail that comes in while a pass of every folder runs is no gap in what the
/// values tell.
#[tokio::test]
async fn news_during_a_check_of_every_folder_leaves_the_values_trusted() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Lunch", &ago(2)));
    let comes = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (answered, server, now) = (mailbox.answer(), mailbox.clone(), comes.clone());
    let answer: Answer = Arc::new(move |body| {
        let of_inbox = body.contains("SyncFolderItems") && body.contains("f-inbox");
        if of_inbox && now.swap(false, std::sync::atomic::Ordering::SeqCst) {
            server.add_item(Mail::message("m-2", "f-inbox", "Meanwhile", &ago(0)));
        }
        answered(body)
    });
    let mut fixture = fixture_answering(answer, MailHistory::All).await;
    fixture.pass().await;
    fixture.pass().await;
    comes.store(true, std::sync::atomic::Ordering::SeqCst);
    fixture.pass().await;
    assert!(fixture.message_id("m-2").await.is_some());
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    let before = mailbox.operations().len();
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert_eq!(asked(&mailbox, before), 0);
}

/// A server that doesn't say when mail in a folder last changed, or whose
/// time stands still, is asked about every folder.
#[tokio::test]
async fn a_server_without_the_values_is_asked_about_every_folder() {
    let (mailbox, mut fixture) = checked_twice().await;
    let folders = fixture.folders().await.len();
    mailbox.lose_clock();
    let before = mailbox.operations().len();
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert_eq!(asked(&mailbox, before), folders);
    let before = mailbox.operations().len();
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert_eq!(asked(&mailbox, before), folders);
    assert!(!since(&mailbox, before).contains(&"GetFolder".to_owned()));

    let (mailbox, mut fixture) = checked_twice().await;
    mailbox.stop_clock();
    mailbox.change_item("m-2", |item| item.flagged = true);
    let starred = kept("Projects", "Budget", false, true);
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert!(!fixture.messages().await.contains(&starred));
    fixture.pass().await;
    assert!(fixture.messages().await.contains(&starred));
    let before = mailbox.operations().len();
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert_eq!(asked(&mailbox, before), folders);
}

/// Without the count of deleted messages, the count of all and the time tell of
/// a deletion, also when a message came in for the one that went.
#[tokio::test]
async fn deletions_show_without_a_count_of_them() {
    let (mailbox, mut fixture) = checked_twice().await;
    mailbox.hide_deletions();
    // The values differ from those with the count, so they settle anew.
    for _ in 0..2 {
        fixture.pass_of(&check(&[]), &HashSet::new()).await;
    }
    let before = mailbox.operations().len();
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert_eq!(asked(&mailbox, before), 0);
    mailbox.delete_item("m-3");
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert!(fixture.message_id("m-3").await.is_none());
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    mailbox.delete_item("m-2");
    mailbox.add_item(Mail::message("m-6", "f-projects", "Instead", &ago(0)));
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert!(fixture.message_id("m-2").await.is_none());
    assert!(fixture.message_id("m-6").await.is_some());
}

/// A folder that is new is listed by the check that finds it, and one that is
/// gone keeps no other from it.
#[tokio::test]
async fn a_check_finds_new_folders_and_misses_none_that_went() {
    let (mailbox, mut fixture) = checked_twice().await;
    mailbox.delete_folder("f-projects");
    mailbox.add_folder("f-travel", ROOT, "Travel");
    mailbox.add_item(Mail::message("m-5", "f-travel", "Tickets", &ago(1)));
    fixture.pass_of(&check(&[]), &HashSet::new()).await;
    assert_eq!(
        fixture.messages().await,
        [
            kept("Inbox", "Lunch", false, false),
            kept("Travel", "Tickets", false, false),
        ]
    );
}

/// A pass without news asks about each folder once and writes nothing.
#[tokio::test]
async fn a_pass_without_news_writes_nothing() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Lunch", &ago(2)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let before = mailbox.operations().len();
    let writes = fixture.ctx.db.writes();
    let pass = fixture.pass().await;
    assert!(pass.inbox_complete && !pass.more, "{pass:?}");
    assert!(!writes.has_changed().unwrap());
    let operations = since(&mailbox, before);
    let folders = fixture.folders().await.len();
    // The tree and the folders' values come before.
    assert_eq!(operations.len(), 2 + folders, "{operations:?}");

    // What comes after it is still seen, in one folder of several.
    mailbox.add_item(Mail::message("m-2", "f-projects", "Budget", &ago(0)));
    fixture.pass().await;
    assert!(fixture.message_id("m-2").await.is_some());
}

impl Fixture {
    async fn start(&self) -> PassStart {
        let account_id = self.config.id;
        let read = self
            .ctx
            .db
            .read(move |conn| PassStart::read(conn, account_id));
        read.await.unwrap()
    }

    /// A pass that goes on from `start`, and whether it left the account at
    /// rest.
    async fn pass_from(&mut self, start: PassStart) -> bool {
        let pass = sync_mail(
            &self.ctx,
            &self.config,
            &mut self.session,
            Some(start),
            &Scope::Check(Changes::default()),
            self.live_since,
            &HashSet::new(),
            &mut self.counted,
        )
        .await
        .unwrap();
        assert!(pass.inbox_complete && !pass.more, "{pass:?}");
        let rest = rest(&self.ctx, &self.config, now_ms()).await.unwrap();
        rest.is_some()
    }
}

/// Each job wakes the store's thread and the account's worker. A check that
/// finds nothing new has one before it asks the server and one after.
#[cfg(desktop)]
#[tokio::test]
async fn a_check_without_news_takes_two_jobs_of_the_store() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Lunch", &ago(2)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    fixture.pass().await;
    let before = fixture.ctx.db.jobs();
    let start = fixture.start().await;
    assert!(fixture.pass_from(start).await);
    assert_eq!(fixture.ctx.db.jobs() - before, 2);

    // A folder made since comes with its mail.
    mailbox.add_folder("f-trips", ROOT, "Trips");
    mailbox.add_item(Mail::message("m-2", "f-trips", "Tickets", &ago(0)));
    let start = fixture.start().await;
    fixture.pass_from(start).await;
    assert!(fixture.message_id("m-2").await.is_some());
}

/// What someone does after a check began to ask the server keeps the account
/// from resting, so the check's end still sends it.
#[tokio::test]
async fn what_is_done_during_a_check_is_kept() {
    for kind in [ActionKind::MarkRead, ActionKind::Move, ActionKind::Trash] {
        let mailbox = Mailbox::new();
        mailbox.add_folder("f-projects", ROOT, "Projects");
        mailbox.add_item(Mail::message("m-1", "f-inbox", "Lunch", &ago(2)));
        let mut fixture = fixture(&mailbox).await;
        fixture.pass().await;
        fixture.pass().await;
        let start = fixture.start().await;
        let message = fixture.message_id("m-1").await.unwrap();
        let folder = match kind {
            ActionKind::Move => Some(fixture.folder_id("Projects").await),
            _ => None,
        };
        fixture.act(message, kind, folder).await;
        let left = fixture.messages().await;
        assert!(!fixture.pass_from(start).await, "{kind:?}");
        fixture.actions().await;
        assert!(fixture.unfinished().await.is_empty(), "{kind:?}");
        fixture.pass().await;
        assert_eq!(fixture.messages().await, left, "{kind:?}");
        let start = fixture.start().await;
        assert!(fixture.pass_from(start).await, "{kind:?}");
    }
}

/// A listing that starts over while a pass without news asks about the other
/// folders goes on in the next pass.
#[tokio::test]
async fn a_listing_started_over_in_a_pass_without_news_goes_on() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Lunch", &ago(2)));
    let store = Arc::new(std::sync::Mutex::new(None::<(std::path::PathBuf, i64)>));
    let (answer, to_list) = (mailbox.answer(), store.clone());
    let answer: Answer = Arc::new(move |body| {
        let of_projects = body.contains("SyncFolderItems") && body.contains("f-projects");
        if of_projects && let Some((path, inbox)) = to_list.lock().unwrap().take() {
            let conn = rusqlite::Connection::open(path).unwrap();
            repo::ews::begin_listing(&conn, inbox, None).unwrap();
        }
        answer(body)
    });
    let mut fixture = fixture_answering(answer, MailHistory::All).await;
    fixture.pass().await;
    let inbox = fixture.folder_id("Inbox").await;
    *store.lock().unwrap() = Some((fixture._dir.path().join("mail.db"), inbox));

    let pass = fixture.pass().await;
    assert!(pass.more && !pass.inbox_complete, "{pass:?}");
    let pass = fixture.pass().await;
    assert!(!pass.more && pass.inbox_complete, "{pass:?}");
    assert!(fixture.message_id("m-1").await.is_some());
}

#[tokio::test]
async fn states_the_server_no_longer_takes_list_the_folders_again() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Quarterly plan", &ago(3)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Lunch", &ago(2)));
    mailbox.add_item(Mail::message("m-3", "f-projects", "Budget", &ago(5)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let (inbox, plan) = (
        fixture.folder_id("Inbox").await,
        fixture.message_id("m-1").await,
    );

    mailbox.forget_states();
    mailbox.delete_item("m-2");
    mailbox.add_item(Mail::message("m-4", "f-inbox", "Offsite", &ago(1)));
    let before = mailbox.operations().len();
    let pass = fixture.pass().await;
    assert!(pass.inbox_current && !pass.more, "{pass:?}");
    let operations = since(&mailbox, before);
    assert_eq!(
        operations
            .iter()
            .filter(|operation| *operation == "SyncFolderHierarchy")
            .count(),
        2
    );
    // The folders and the mail met again keep their rows; what wasn't met
    // went.
    assert_eq!(fixture.folder_id("Inbox").await, inbox);
    assert_eq!(fixture.message_id("m-1").await, plan);
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Offsite", false, false),
            kept("Inbox", "Quarterly plan", false, false),
            kept("Projects", "Budget", false, false),
        ]
    );
}

#[tokio::test]
async fn a_long_listing_goes_on_in_the_next_pass() {
    let mailbox = Mailbox::new();
    mailbox.set_page(2);
    for n in 0..10 {
        mailbox.add_item(Mail::message(
            &format!("m-{n}"),
            "f-inbox",
            &format!("Message {n}"),
            &ago(n + 1),
        ));
    }
    let mut fixture = fixture(&mailbox).await;

    let pass = fixture.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    // Four pages of two, newest first.
    let subjects = |messages: Vec<Kept>| {
        let mut subjects = messages
            .into_iter()
            .map(|(_, subject, ..)| subject)
            .collect::<Vec<_>>();
        subjects.sort();
        subjects
    };
    assert_eq!(
        subjects(fixture.messages().await),
        (0..8).map(|n| format!("Message {n}")).collect::<Vec<_>>()
    );

    // A shorter history while the listing runs is kept, as the rest of
    // the listing skips what came before it.
    fixture.config.settings.mail_history = MailHistory::OneMonth;
    let pass = fixture.pass().await;
    assert!(!pass.more && pass.inbox_current, "{pass:?}");
    assert_eq!(
        subjects(fixture.messages().await),
        (0..10).map(|n| format!("Message {n}")).collect::<Vec<_>>()
    );
    let account_id = fixture.config.id;
    let inbox = fixture
        .ctx
        .db
        .read(move |conn| repo::ews::synced_folders(conn, account_id))
        .await
        .unwrap()
        .into_iter()
        .find(|folder| folder.role.as_deref() == Some(roles::INBOX))
        .unwrap();
    assert!(!inbox.listing);
    assert_eq!(
        inbox.history_from,
        MailHistory::OneMonth.cutoff_ms_at(now_ms())
    );
}

#[tokio::test]
async fn the_mail_history_bounds_a_listing_and_a_longer_one_lists_again() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-new", "f-inbox", "Recent", &ago(2)));
    mailbox.add_item(Mail::message("m-old", "f-inbox", "Last year", &ago(400)));
    let mut fixture = fixture_with(&mailbox, MailHistory::OneMonth).await;
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![kept("Inbox", "Recent", false, false)]
    );
    // The server counts the unread mail before the history too.
    assert_eq!(fixture.unread_on_server("Inbox").await, (Some(2), Some(1)));

    // Mail new to the folder comes whenever it was received, as a message
    // moved in from another folder keeps its date.
    mailbox.add_item(Mail::message("m-moved", "f-inbox", "Moved in", &ago(500)));
    // Read and flagged elsewhere: what's only there stays there, but its
    // count changes.
    mailbox.set_read("m-old", true);
    mailbox.change_item("m-old", |item| item.flagged = true);
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Moved in", false, false),
            kept("Inbox", "Recent", false, false),
        ]
    );
    assert_eq!(fixture.unread_on_server("Inbox").await, (Some(2), Some(0)));

    fixture.config.settings.mail_history = MailHistory::All;
    let moved = fixture.message_id("m-moved").await;
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Last year", true, true),
            kept("Inbox", "Moved in", false, false),
            kept("Inbox", "Recent", false, false),
        ]
    );
    assert_eq!(fixture.message_id("m-moved").await, moved);
    // A longer history lists the folder once.
    let before = mailbox.operations().len();
    fixture.pass().await;
    assert!(!since(&mailbox, before).contains(&"GetItem".to_owned()));
}

#[tokio::test]
async fn items_of_every_mail_kind_are_read_with_the_properties_they_have() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-posts", ROOT, "Team posts");
    mailbox.add_item(Mail {
        element: "PostItem",
        ..Mail::message("p-1", "f-posts", "Welcome", &ago(2))
    });
    mailbox.add_item(Mail {
        element: "Item",
        ..Mail::message("i-1", "f-inbox", "Shared folder", &ago(3))
    });
    // An item that says it's a message but has only an item's properties.
    mailbox.add_item(Mail {
        element: "Item",
        listed_as: Some("Message"),
        ..Mail::message("i-2", "f-inbox", "Custom form", &ago(4))
    });
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plain", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Custom form", false, false),
            kept("Inbox", "Plain", false, false),
            kept("Inbox", "Shared folder", false, false),
            kept("Team posts", "Welcome", false, false),
        ]
    );
}

/// Downloads until `ready` says that something else waits, which it's asked
/// before each body and while one is under way.
async fn ahead_until(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &super::Mailbox,
    mut ready: impl FnMut() -> bool,
) -> Result<bool> {
    let wake = std::future::poll_fn(|_| match ready() {
        true => std::task::Poll::Ready(()),
        false => std::task::Poll::Pending,
    });
    let mut ahead = Ahead::default();
    let (woken, done) = download_ahead(ctx, config, client, &mut ahead, wake).await;
    done.map(|()| woken.is_some())
}

/// The bodies that download at a time. Returns whether there were some.
pub(super) async fn one_ahead(
    ctx: &SyncCtx,
    config: &AccountConfig,
    client: &super::Mailbox,
) -> Result<bool> {
    let mut asked = 0;
    let once = || {
        asked += 1;
        asked > 1
    };
    ahead_until(ctx, config, client, once).await
}

/// Each body is a request of its own, and one transaction stores them all.
#[tokio::test]
async fn bodies_that_come_ahead_are_stored_together() {
    let mailbox = Mailbox::new();
    for id in ["m-1", "m-2", "m-3"] {
        mailbox.add_item(Mail::message(id, "f-inbox", id, &ago(2)));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let mut events = fixture.ctx.bus.subscribe();
    let before = mailbox.operations().len();
    let (ctx, config, client) = (&fixture.ctx, &fixture.config, &fixture.session.client);
    // Nothing waits any more, so what came is stored.
    assert!(!ahead_until(ctx, config, client, || false).await.unwrap());
    assert_eq!(since(&mailbox, before), ["GetItem"; 3]);
    for id in ["m-1", "m-2", "m-3"] {
        assert_eq!(fixture.body(id).await.0, "cached");
    }
    let mut told = 0;
    while let Ok(event) = events.try_recv() {
        told += usize::from(matches!(event, CoreEvent::MailUpdated { .. }));
    }
    assert_eq!(told, 1);
}

#[tokio::test]
async fn bodies_download_ahead_and_attachments_come_from_them() {
    let mailbox = Mailbox::new();
    let report = Mail {
        mime: concat!(
            "From: Ana <ana@example.test>\r\nTo: me@example.test\r\nSubject: Report\r\n",
            "Message-ID: <r-1@example.test>\r\nDate: Mon, 7 Dec 2026 10:00:00 +0000\r\n",
            "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n",
            "--b1\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nThe report is attached.\r\n",
            "--b1\r\nContent-Type: text/plain; name=\"report.txt\"\r\n",
            "Content-Disposition: attachment; filename=\"report.txt\"\r\n\r\n",
            "Quarterly numbers.\r\n--b1--\r\n",
        )
        .into(),
        ..Mail::message("m-1", "f-inbox", "Report", &ago(2))
    };
    mailbox.add_item(report);
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Lunch", &ago(3)));
    mailbox.add_item(Mail::message("m-3", "f-inbox", "Deleted soon", &ago(4)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;

    // Nothing downloads ahead for an account that keeps headers alone.
    let mut headers_only = fixture.config.clone();
    headers_only.settings.download = DownloadPolicy::Headers;
    let before = mailbox.operations().len();
    assert!(
        !one_ahead(&fixture.ctx, &headers_only, &fixture.session.client)
            .await
            .unwrap()
    );
    assert!(since(&mailbox, before).is_empty());

    // Gone from the server before its body came: it waits as a failed body
    // does, and the next comes.
    mailbox.delete_item("m-3");
    for _ in 0..3 {
        assert!(fixture.download_ahead().await);
    }
    assert!(!fixture.download_ahead().await);
    let (state, path) = fixture.body("m-1").await;
    assert_eq!(state, "cached");
    let path = path.unwrap();
    assert!(path.ends_with(".ews.eml"), "{path}");
    assert!(
        std::fs::read_to_string(&path)
            .unwrap()
            .contains("Quarterly numbers.")
    );
    assert_eq!(fixture.body("m-2").await.0, "cached");
    assert_ne!(fixture.body("m-3").await.0, "cached");

    let message_id = fixture.message_id("m-1").await.unwrap();
    let attachment_id = fixture
        .ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id FROM attachments WHERE message_id = ?1 AND filename = 'report.txt'",
                [message_id],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    let mut client = None;
    let before = mailbox.operations().len();
    let bytes = fetch_attachment(&fixture.ctx, &fixture.config, &mut client, attachment_id)
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&bytes).trim(), "Quarterly numbers.");
    assert!(since(&mailbox, before).is_empty());
    // A stored message whose file went downloads again.
    std::fs::remove_file(&path).unwrap();
    let bytes = fetch_attachment(&fixture.ctx, &fixture.config, &mut client, attachment_id)
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&bytes).trim(), "Quarterly numbers.");
    assert_eq!(since(&mailbox, before), vec!["GetItem".to_owned()]);
    assert!(std::path::Path::new(&path).exists());
}

/// A message whose sender asked for a read receipt, delivered with the
/// header that asks.
fn asking(id: &str, subject: &str) -> Mail {
    let mut mail = Mail {
        message_flags: Some(NOTIFY_READ),
        delivered: true,
        ..Mail::message(id, "f-inbox", subject, &ago(1))
    };
    mail.mime = mail.mime.replace(
        "Subject:",
        "Disposition-Notification-To: Ana <ana@example.test>\r\nSubject:",
    );
    mail
}

#[tokio::test]
async fn changes_queued_here_reach_the_server_and_moves_keep_the_new_ids() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(2)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Offer", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let plan = fixture.message_id("m-1").await.unwrap();
    let offer = fixture.message_id("m-2").await.unwrap();
    // The folder Outlook's Archive button files mail in is known by its
    // name, and stays the user's to rename.
    let archive = fixture.folder_id("Archive").await;
    assert!(
        fixture
            .folders()
            .await
            .contains(&("Archive".into(), Some(roles::ARCHIVE.into())))
    );
    let can_rename = fixture
        .ctx
        .db
        .read(move |conn| Ok(repo::folders::get(conn, archive)?.unwrap().can_rename))
        .await
        .unwrap();
    assert!(can_rename);
    fixture.act(plan, ActionKind::MarkRead, None).await;
    fixture.act(plan, ActionKind::Star, None).await;
    fixture.act(offer, ActionKind::Archive, None).await;

    fixture.actions().await;
    let flagged = mailbox.item("m-1").unwrap();
    assert!(flagged.is_read && flagged.flagged);
    let [moved] = <[Mail; 1]>::try_from(mailbox.items_in("f-archive")).unwrap();
    assert_eq!(moved.subject, "Offer");
    assert_eq!(fixture.message_id(&moved.id).await, Some(offer));
    assert!(fixture.unfinished().await.is_empty());
    // The next pass reads what the changes made, and brings nothing twice.
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Archive", "Offer", false, false),
            kept("Inbox", "Plan", true, true)
        ]
    );
}

#[tokio::test]
async fn a_change_to_mail_gone_from_the_server_forgets_it() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(2)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let plan = fixture.message_id("m-1").await.unwrap();
    // Deleted on another device before this one heard of it.
    mailbox.delete_item("m-1");
    fixture.act(plan, ActionKind::MarkRead, None).await;

    fixture.actions().await;
    assert!(fixture.messages().await.is_empty());
    assert!(fixture.unfinished().await.is_empty());
}

#[tokio::test]
async fn marking_a_folder_read_leaves_the_mail_that_came_since() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Old", &ago(3)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "New", &ago(0)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let (account_id, inbox) = (fixture.config.id, fixture.folder_id("Inbox").await);
    let before = now_ms() - 24 * 60 * 60 * 1000;
    fixture
        .ctx
        .db
        .write(move |conn| {
            let payload = serde_json::json!({ "folderId": inbox, "before": before });
            repo::actions::enqueue(
                conn,
                account_id,
                "mark_folder_read",
                None,
                None,
                &payload,
                None,
            )
        })
        .await
        .unwrap();

    fixture.actions().await;
    assert!(mailbox.item("m-1").unwrap().is_read);
    assert!(!mailbox.item("m-2").unwrap().is_read);
    assert!(fixture.unfinished().await.is_empty());
}

#[tokio::test]
async fn rules_that_wait_for_a_body_get_it_in_the_same_pass() {
    let mailbox = Mailbox::new();
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let account_id = fixture.config.id;
    fixture
        .ctx
        .db
        .write(move |conn| {
            let rule = crate::models::MailRule {
                id: 0,
                account_id: Some(account_id),
                name: "Invoices".into(),
                enabled: true,
                match_all: true,
                conditions: vec![crate::models::RuleCondition {
                    field: crate::models::RuleField::Body,
                    header: String::new(),
                    op: crate::models::RuleOp::Contains,
                    value: "invoice".into(),
                    negate: false,
                }],
                actions: vec![crate::models::RuleAction::MarkRead],
                stop: false,
            };
            repo::rules::save(conn, &rule, now_ms()).map(drop)
        })
        .await
        .unwrap();
    // Its body says "About Your invoice."
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Your invoice", &ago(0)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Lunch", &ago(0)));

    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Lunch", false, false),
            kept("Inbox", "Your invoice", true, false)
        ]
    );
    assert_eq!(fixture.body("m-1").await.0, "cached");
    fixture.actions().await;
    assert!(mailbox.item("m-1").unwrap().is_read);
    assert!(!mailbox.item("m-2").unwrap().is_read);
}

#[tokio::test]
async fn mail_on_its_way_out_waits_until_the_server_files_it() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail {
        is_draft: true,
        message_flags: Some(SUBMITTED),
        ..Mail::message("o-1", "f-drafts", "Leaving", &ago(0))
    });
    mailbox.add_item(Mail {
        is_draft: true,
        ..Mail::message("d-1", "f-drafts", "Notes", &ago(1))
    });
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        vec![kept("Drafts", "Notes", false, false)]
    );
    // A draft that another device sends leaves Drafts.
    mailbox.change_item("d-1", |item| item.message_flags = Some(SUBMITTED));
    fixture.pass().await;
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test]
async fn a_receipt_answered_on_another_device_is_not_asked_about_here() {
    let mailbox = Mailbox::new();
    mailbox.add_item(asking("m-1", "Plan"));
    mailbox.add_item(asking("m-2", "Offer"));
    mailbox.add_item(asking("m-3", "Notes"));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    assert_eq!(fixture.receipts_waiting().await, ["Notes", "Offer", "Plan"]);

    // Answered elsewhere without reading it here, read elsewhere, and left
    // as it was.
    mailbox.change_item("m-1", |item| item.message_flags = Some(0));
    mailbox.set_read("m-2", true);
    fixture.pass().await;
    assert_eq!(fixture.receipts_waiting().await, ["Notes"]);
}

#[tokio::test]
async fn a_folder_left_out_syncs_when_it_is_checked() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive 2020");
    mailbox.add_item(Mail::message("m-1", "f-archive", "Old project", &ago(9)));
    let mut fixture = fixture(&mailbox).await;
    fixture
        .config
        .settings
        .unsynced_folders
        .insert("Archive 2020".into());
    fixture.pass().await;
    assert!(fixture.messages().await.is_empty());

    let archive = fixture.folder_id("Archive 2020").await;
    fixture.pass_checking(&HashSet::from([archive])).await;
    assert_eq!(
        fixture.messages().await,
        vec![kept("Archive 2020", "Old project", false, false)]
    );
}

/// A body Exchange couldn't download is released as failed, and the reader
/// is told, instead of loading until the message is opened again (#1116).
#[tokio::test]
async fn an_exchange_body_that_failed_to_download_says_so() {
    use crate::sync::body_failures::{BodyFailure, testing};
    // Without a password, the request fails before it reaches the server.
    let mut fixture = testing::refused("exchange", false).await;
    let requests = fixture.request();
    body_actor(fixture.ctx.clone(), fixture.config.clone(), requests).await;
    fixture.assert_failed(BodyFailure::Failed).await;
}

/// An attachment nobody waits for anymore doesn't hold up what is opened
/// next (#1701).
#[tokio::test]
async fn issue_1701_an_exchange_attachment_nobody_waits_for_makes_way() {
    use crate::sync::body_failures::testing;
    let mut fixture = testing::refused("exchange", true).await;
    // A server that takes the connection and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    fixture.config.ews_url = format!("https://{address}/EWS/Exchange.asmx");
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
                "INSERT INTO attachments (id, message_id, part_id) VALUES (7, ?1, '2')",
                [testing::MESSAGE],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let (tx, requests) = mpsc::channel(1);
    let (complete, waiting) = oneshot::channel();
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

/// A message moves while its body downloads, which gives it a new id. It is
/// read again under that one. If it moves then too, it isn't left loading,
/// which would hold up the messages after it (#1181).
#[tokio::test]
async fn a_message_that_moves_while_it_downloads_does_not_stay_loading() {
    for (moves, ends) in [(1, "cached"), (2, "none")] {
        let mailbox = Arc::new(Mailbox::new());
        mailbox.add_item(Mail::message("m-0", "f-inbox", "Plan", &ago(2)));
        let to_move = Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
        let (server, moving) = (Arc::clone(&mailbox), Arc::clone(&to_move));
        let answered = mailbox.answer();
        let moved = std::sync::atomic::AtomicUsize::new(0);
        let answer: Answer = Arc::new(move |body| {
            let reply = answered(body);
            if let Some(db) = &*moving.lock().unwrap()
                && body.contains("IncludeMimeContent>true")
            {
                let times = moved.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if times < moves {
                    let (from, to) = (format!("m-{times}"), format!("m-{}", times + 1));
                    server.move_item(&from, "f-inbox", &to);
                    let conn = rusqlite::Connection::open(db).unwrap();
                    let sql = "UPDATE messages SET ews_id = ?2 WHERE ews_id = ?1";
                    assert_eq!(conn.execute(sql, [from, to]).unwrap(), 1);
                }
            }
            reply
        });
        let mut fixture = fixture_answering(answer, MailHistory::All).await;
        fixture.pass().await;
        let message_id = fixture.message_id("m-0").await.unwrap();
        let claimed = fixture
            .ctx
            .db
            .write(move |conn| repo::messages::begin_body_fetch(conn, message_id));
        assert!(claimed.await.unwrap());
        *to_move.lock().unwrap() = Some(fixture._dir.path().join("mail.db"));
        let (requests, asked) = mpsc::channel(1);
        requests
            .try_send(PriorityFetchCmd::Body(message_id))
            .unwrap();
        drop(requests);
        body_actor(fixture.ctx.clone(), fixture.config.clone(), asked).await;
        assert_eq!(fixture.body(&format!("m-{moves}")).await.0, ends);
    }
}

/// An Exchange server that can't be reached says to check the connection.
#[tokio::test]
async fn an_exchange_server_out_of_reach_says_to_check_the_connection() {
    use crate::sync::body_failures::{BodyFailure, testing};
    let mut fixture = testing::refused("exchange", true).await;
    let requests = fixture.request();
    body_actor(fixture.ctx.clone(), fixture.config.clone(), requests).await;
    fixture.assert_failed(BodyFailure::Unreachable).await;
}

/// An Exchange server that answers it's unavailable for now was reached,
/// so the reader only says the message couldn't be downloaded.
#[tokio::test]
async fn an_exchange_server_unavailable_for_now_is_not_a_connection_problem() {
    use crate::exchange::test_server::Reply;
    use crate::sync::body_failures::{BodyFailure, testing};
    let mut fixture = testing::refused("exchange", true).await;
    let server = FakeExchange::start(Setup {
        offers: Vec::new(),
        answer: Arc::new(|_| Reply::new(503, "")),
        ..Setup::ntlm()
    })
    .await;
    let url = server.url();
    let mut settings = fixture.config.settings.clone();
    settings.connection.trusted_certificate_pem = CERT.into();
    fixture.config = fixture
        .ctx
        .db
        .write(move |conn| {
            conn.execute("UPDATE accounts SET ews_url = ?1 WHERE id = 1", [&url])?;
            repo::accounts::set_settings(conn, 1, &settings)?;
            Ok(repo::accounts::get_config(conn, 1)?.unwrap())
        })
        .await
        .unwrap();
    let requests = fixture.request();
    body_actor(fixture.ctx.clone(), fixture.config.clone(), requests).await;
    fixture.assert_failed(BodyFailure::Failed).await;
}

#[tokio::test]
async fn a_pass_of_what_events_named_reads_only_those_folders() {
    let mailbox = Mailbox::new();
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Pushed", &ago(0)));
    mailbox.add_item(Mail::message("m-2", "f-junk", "Not yet", &ago(0)));
    let before = mailbox.operations().len();

    let inbox = Scope::Pushed(crate::exchange::notifications::Changes {
        folders: HashSet::from(["f-inbox".to_owned()]),
        tree: false,
    });
    fixture.pass_of(&inbox, &HashSet::new()).await;
    assert_eq!(
        fixture.messages().await,
        vec![kept("Inbox", "Pushed", false, false)]
    );
    let operations = &mailbox.operations()[before..];
    assert!(
        !operations.contains(&"SyncFolderHierarchy".to_owned()),
        "{operations:?}"
    );
    let listed = mailbox.requests("SyncFolderItems");
    assert!(listed[listed.len() - 1].contains(r#"Id="f-inbox""#));
    assert_eq!(
        operations
            .iter()
            .filter(|operation| *operation == "SyncFolderItems")
            .count(),
        1
    );

    // The tree, when events said it changed, then the folders named.
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-3", "f-projects", "Plans", &ago(0)));
    let projects = Scope::Pushed(crate::exchange::notifications::Changes {
        folders: HashSet::from(["f-projects".to_owned()]),
        tree: true,
    });
    fixture.pass_of(&projects, &HashSet::new()).await;
    assert_eq!(
        fixture.messages().await,
        vec![
            kept("Inbox", "Pushed", false, false),
            kept("Projects", "Plans", false, false),
        ]
    );
    // A pass of everything finds the rest.
    fixture.pass().await;
    assert_eq!(fixture.messages().await.len(), 3);
}

/// The worker syncs the folders the store says, though the settings sent to
/// it are older and leave one out.
#[tokio::test]
async fn a_pass_uses_the_stored_choice_of_folders() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-projects", ROOT, "Projects");
    mailbox.add_item(Mail::message("m-1", "f-projects", "Plans", &ago(0)));
    let fixture = fixture(&mailbox).await;
    let config = fixture.config.clone();
    let mut sent = config.settings.clone();
    sent.unsynced_folders.insert("Projects".into());
    let (_settings, settings_rx) = watch::channel(sent);
    let (_commands, rx) = mpsc::channel(8);
    let (_bodies, body_rx) = mpsc::channel(8);
    let tasks = spawn(
        fixture.ctx.clone(),
        config,
        rx,
        body_rx,
        settings_rx,
        FolderChecks::default(),
        mpsc::channel(1).0.downgrade(),
    );
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        while fixture.messages().await != [kept("Projects", "Plans", false, false)] {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the folder was never synced");
    for task in tasks {
        task.abort();
    }
}

/// Has `time` go by, and lets what was waiting for it start. The clock runs
/// while the databases are asked, as they have threads of their own.
async fn goes_by(time: Duration) {
    tokio::time::pause();
    tokio::time::advance(time).await;
    tokio::time::resume();
    tokio::time::sleep(Duration::from_millis(50)).await;
}

impl Fixture {
    /// The task of the account's calendars, once they were read.
    async fn calendars(&self) -> crate::caldav::task::CalTaskHandle {
        crate::exchangecal::keep(&self.ctx, &self.config).await;
        let calendars = self.ctx.calendars.handle(self.config.id).await.unwrap();
        calendars.sync_now().await;
        calendars.sync_now().await;
        calendars
    }

    /// Leaves the mail's sign-in for the calendars, as the worker does after
    /// a check.
    async fn mail_checked(&self) {
        let super::Mailbox::Ews(client) = &self.session.client else {
            unreachable!()
        };
        let signed_in = MailSession::Exchange(client.clone());
        self.ctx
            .calendars
            .mail_checked(self.config.id, signed_in)
            .await;
    }
}

/// The calendars are checked right after the mail, over its connection, when
/// their time is about up. Without checks of mail they keep to their own.
#[tokio::test]
async fn calendars_are_checked_with_the_mail() {
    let mailbox = Mailbox::new();
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let calendars = fixture.calendars().await;
    let before = calendars.finished();

    // They were just checked.
    fixture.mail_checked().await;
    goes_by(Duration::from_secs(1)).await;
    assert_eq!(calendars.finished(), before);

    goes_by(Duration::from_secs(280)).await;
    fixture.pass().await;
    let seen = fixture._server.seen();
    let connection = seen.last().unwrap().connection;
    fixture.mail_checked().await;
    calendars.finishes(before + 1).await;
    let asked = fixture._server.seen().split_off(seen.len());
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|asked| asked.connection == connection));

    // The mail's next check may still come, and then it doesn't.
    goes_by(Duration::from_secs(305)).await;
    assert_eq!(calendars.finished(), before + 1);
    goes_by(Duration::from_secs(30)).await;
    calendars.finishes(before + 2).await;
    // Nothing waits for it after that.
    goes_by(Duration::from_secs(301)).await;
    calendars.finishes(before + 3).await;
}

/// Calendars that can't be read leave the mail alone, whose connection they
/// used.
#[tokio::test]
async fn calendars_that_fail_leave_the_mail_alone() {
    let mailbox = Mailbox::new();
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let calendars = fixture.calendars().await;
    let before = calendars.finished();
    goes_by(Duration::from_secs(290)).await;
    fixture.pass().await;

    mailbox.refuse("SyncFolderItems", "ErrorInternalServerError");
    let asked = mailbox.requests("SyncFolderItems").len();
    fixture.mail_checked().await;
    calendars.finishes(before + 1).await;
    assert!(mailbox.requests("SyncFolderItems").len() > asked);
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plans", &ago(0)));
    fixture.pass().await;
    assert_eq!(fixture.messages().await.len(), 1);
}

/// The worker with push on: the server's events bring mail in without a
/// check, with passes of the folder they name.
#[tokio::test]
async fn pushed_mail_comes_in_without_a_check() {
    let mailbox = Mailbox::new();
    // A page holds one change, so a burst takes more than one pass.
    mailbox.set_page(1);
    let fixture = fixture(&mailbox).await;
    let mut config = fixture.config.clone();
    config.settings.push = true;
    config.settings.check_interval = crate::models::CheckInterval::Minutes(60);
    crate::db::testutil::store_settings(&fixture.ctx.db, &config).await;
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let (commands, rx) = mpsc::channel(8);
    let (_bodies, body_rx) = mpsc::channel(8);
    let mut events = fixture.ctx.bus.subscribe();
    // The account's calendars come with its first pass. A stand-in for
    // their task sees that, and keeps their requests out of these counts.
    let mut calendars = fixture.ctx.calendars.watch(config.id).await;
    let tasks = spawn(
        fixture.ctx.clone(),
        config,
        rx,
        body_rx,
        settings_rx,
        FolderChecks::default(),
        mpsc::channel(1).0.downgrade(),
    );
    let patience = std::time::Duration::from_secs(20);
    // The first pass, the subscription, and the pass of everything after it.
    let mut ended = 0;
    tokio::time::timeout(patience, async {
        while ended < 2 {
            if let Ok(CoreEvent::NetworkState { online: true }) = events.recv().await {
                ended += 1;
            }
        }
    })
    .await
    .expect("two passes");
    tokio::time::timeout(patience, calendars.recv())
        .await
        .expect("the calendars' first cycle");
    fixture.ctx.calendars.offered(fixture.config.id).await;
    assert_eq!(mailbox.subscriptions().len(), 1);
    assert_eq!(mailbox.requests("SyncFolderHierarchy").len(), 2);

    let before = mailbox.operations().len();
    for n in 0..6 {
        mailbox.add_item(Mail::message(
            &format!("m-{n}"),
            "f-inbox",
            &format!("Pushed {n}"),
            &ago(0),
        ));
    }
    tokio::time::timeout(patience, async {
        while fixture.messages().await.len() < 6 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the pushed mail");
    let operations = mailbox.operations()[before..].to_vec();
    // The tree once, for the Inbox's own event, and only the Inbox's items,
    // in two passes.
    assert_eq!(
        operations
            .iter()
            .filter(|operation| *operation == "SyncFolderHierarchy")
            .count(),
        1,
        "{operations:?}"
    );
    let listed = mailbox.requests("SyncFolderItems");
    let pushed = &listed[listed.len()
        - operations
            .iter()
            .filter(|o| *o == "SyncFolderItems")
            .count()..];
    assert!(pushed.len() >= 6, "{}", pushed.len());
    assert!(
        pushed
            .iter()
            .all(|request| request.contains(r#"Id="f-inbox""#))
    );

    let _ = commands.send(SyncCmd::Shutdown).await;
    for task in tasks {
        task.abort();
    }
}

/// The account, on the server at `port`.
fn at_port(config: &AccountConfig, port: u16) -> AccountConfig {
    let mut config = AccountConfig {
        ews_url: format!("https://127.0.0.1:{port}/EWS/Exchange.asmx"),
        ..config.clone()
    };
    config.settings.push = false;
    config
}

#[tokio::test]
async fn an_exchange_account_is_back_soon_after_its_server() {
    let server = crate::sync::outage::Outage::start().await;
    let fixture = fixture(&Mailbox::new()).await;
    let config = at_port(&fixture.config, server.port);
    crate::db::testutil::store_settings(&fixture.ctx.db, &config).await;
    let (commands, rx) = mpsc::channel(8);
    let (_bodies, body_rx) = mpsc::channel(8);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let tasks = spawn(
        fixture.ctx.clone(),
        config,
        rx,
        body_rx,
        settings_rx,
        FolderChecks::default(),
        mpsc::channel(1).0.downgrade(),
    );
    server
        .passes(&fixture.ctx, fixture.config.id, || {
            commands.try_send(SyncCmd::RunActions).unwrap()
        })
        .await;
    for task in tasks {
        task.abort();
    }
}

#[tokio::test]
async fn an_exchange_account_tries_once_the_network_is_back() {
    let server = crate::sync::outage::Outage::start().await;
    let fixture = fixture(&Mailbox::new()).await;
    let config = at_port(&fixture.config, server.port);
    crate::db::testutil::store_settings(&fixture.ctx.db, &config).await;
    let (commands, rx) = mpsc::channel(8);
    let (_bodies, body_rx) = mpsc::channel(8);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let tasks = spawn(
        fixture.ctx.clone(),
        config,
        rx,
        body_rx,
        settings_rx,
        FolderChecks::default(),
        mpsc::channel(1).0.downgrade(),
    );
    server
        .is_tried_once_the_network_is_back(&fixture.ctx.db, || {
            commands.try_send(SyncCmd::NetworkBack).unwrap()
        })
        .await;
    for task in tasks {
        task.abort();
    }
}

/// The account's worker until it is dropped, which checks only when asked.
struct Worker {
    commands: mpsc::Sender<SyncCmd>,
    /// Hears when the submission worker is to look for sends.
    sends: mpsc::Receiver<()>,
    _wake: mpsc::Sender<()>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    _bodies: mpsc::Sender<PriorityFetchCmd>,
    _settings: watch::Sender<AccountSettings>,
}

impl Worker {
    async fn start<T>(fixture: &Fixture<T>) -> Self {
        let mut config = fixture.config.clone();
        config.settings.push = false;
        config.settings.check_interval = CheckInterval::Manual;
        crate::db::testutil::store_settings(&fixture.ctx.db, &config).await;
        let (commands, rx) = mpsc::channel(32);
        let (_bodies, body_rx) = mpsc::channel(8);
        let (_settings, settings_rx) = watch::channel(config.settings.clone());
        let ctx = fixture.ctx.clone();
        let checks = FolderChecks::default();
        let (wake, sends) = mpsc::channel(1);
        Self {
            commands,
            sends,
            tasks: spawn(
                ctx,
                config,
                rx,
                body_rx,
                settings_rx,
                checks,
                wake.downgrade(),
            ),
            _wake: wake,
            _bodies,
            _settings,
        }
    }

    /// Tells it of changes.
    fn run_actions(&self) {
        self.commands.try_send(SyncCmd::RunActions).unwrap();
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Waits for a pass that ended as `online` says.
async fn a_pass(events: &mut broadcast::Receiver<CoreEvent>, online: bool) {
    loop {
        match events.recv().await {
            Ok(CoreEvent::NetworkState { online: now }) if now == online => return,
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
            Err(error) => panic!("{error}"),
        }
    }
}

/// Makes all that waits for its next try due now.
async fn all_due(fixture: &Fixture) {
    let due = fixture.ctx.db.write(|conn| {
        conn.execute(
            "UPDATE pending_actions SET not_before = NULL WHERE state = 'pending'",
            [],
        )?;
        Ok(())
    });
    due.await.unwrap();
}

/// A gateway that answers for a server that is away says 503. The changes
/// wait until the server is back, and one that the server fails over each
/// time still ends, as it holds up no other.
#[tokio::test]
async fn only_a_server_that_is_there_uses_up_the_tries_of_a_change() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    for id in ["m-1", "m-2"] {
        mailbox.add_item(Mail::message(id, "f-inbox", id, &ago(1)));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let first = fixture.message_id("m-1").await.unwrap();
    let second = fixture.message_id("m-2").await.unwrap();
    fixture.act(first, ActionKind::Archive, None).await;
    let everything = [
        "GetFolder",
        "SyncFolderHierarchy",
        "SyncFolderItems",
        "UpdateItem",
        "MoveItem",
    ];
    // Twelve times all that waits is due and the longest wait is over. The
    // clock moves only after a pass failed, when no request is on its way.
    mailbox.go_away_for(&everything);
    tokio::time::pause();
    let mut events = fixture.ctx.bus.subscribe();
    let worker = Worker::start(&fixture).await;
    for _ in 0..12 {
        at_this_moment(a_pass(&mut events, false)).await;
        at_this_moment(all_due(&fixture)).await;
        tokio::time::advance(Duration::from_secs(400)).await;
        worker.run_actions();
    }
    at_this_moment(a_pass(&mut events, false)).await;
    drop(worker);
    tokio::time::resume();
    let waiting = fixture.waiting().await;
    assert_eq!(waiting.len(), 1);
    assert!(waiting[0].0 <= 1, "{waiting:?}");

    // Now it is there, and fails over the move alone.
    mailbox.go_away_for(&["MoveItem"]);
    fixture.act(second, ActionKind::Star, None).await;
    let worker = Worker::start(&fixture).await;
    let tries = async || {
        let read = fixture.ctx.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT attempts, state = 'failed' FROM pending_actions WHERE message_id = ?1",
                [first],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, bool>(1)?)),
            )?)
        });
        read.await.unwrap()
    };
    let mut before = tries().await;
    for _ in 0..12 {
        all_due(&fixture).await;
        worker.run_actions();
        let started = std::time::Instant::now();
        while tries().await == before {
            assert!(started.elapsed() < A_LONG_TIME, "{before:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        before = tries().await;
        if before.1 {
            break;
        }
    }
    assert!(mailbox.item("m-2").unwrap().flagged);
    let unfinished = fixture.unfinished().await;
    let [(kind, state, _)] = unfinished.as_slice() else {
        panic!("{unfinished:?}");
    };
    assert_eq!((kind.as_str(), state.as_str()), ("archive", "failed"));
}

/// A mark that the server gives no answer to each time, and a move made after
/// it. The mark has a time for its next try and the move has none, so it goes
/// at once.
#[tokio::test]
async fn a_change_behind_one_without_an_answer_goes_at_once() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    for id in ["m-1", "m-2"] {
        mailbox.add_item(Mail::message(id, "f-inbox", id, &ago(1)));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let marked = fixture.message_id("m-1").await.unwrap();
    let moved = fixture.message_id("m-2").await.unwrap();
    let mut events = fixture.ctx.bus.subscribe();
    let worker = Worker::start(&fixture).await;
    let first_pass = tokio::time::timeout(A_LONG_TIME, a_pass(&mut events, true));
    first_pass.await.expect("the first pass");

    mailbox.go_away_for(&["UpdateItem"]);
    fixture.act(marked, ActionKind::Star, None).await;
    fixture.act(moved, ActionKind::Archive, None).await;
    worker.run_actions();
    let there = async {
        while mailbox.items_in("f-archive").is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let there = tokio::time::timeout(A_LONG_TIME, there).await;
    there.expect("the move behind the mark");
    assert!(!mailbox.item("m-1").unwrap().flagged);
}

/// A server that answers each check but no change gets no more of them than the
/// two that a pass asks for. The rest waits for the next.
#[tokio::test]
async fn changes_without_an_answer_bring_no_pass_after_pass() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    for id in ["m-1", "m-2", "m-3"] {
        mailbox.add_item(Mail::message(id, "f-inbox", id, &ago(1)));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let changes = [
        ("m-1", ActionKind::Star),
        ("m-2", ActionKind::Archive),
        ("m-3", ActionKind::Trash),
    ];
    for (id, change) in changes {
        let id = fixture.message_id(id).await.unwrap();
        fixture.act(id, change, None).await;
    }
    mailbox.go_away_for(&["UpdateItem", "MoveItem"]);
    let mut events = fixture.ctx.bus.subscribe();
    let _worker = Worker::start(&fixture).await;
    let pass = tokio::time::timeout(A_LONG_TIME, a_pass(&mut events, true));
    pass.await.expect("the pass");
    // Time for another, should it follow.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let waiting = fixture.waiting().await;
    assert_eq!(waiting.len(), 3);
    let tried = waiting.iter().filter(|(tries, _)| *tries > 0).count();
    assert_eq!(tried, 2, "{waiting:?}");
}

/// An event names the Inbox, and a move given up in that pass has it look at
/// every folder. When the server then asks to wait, the pass after that looks
/// at every folder as well.
#[tokio::test]
async fn a_pass_widened_to_every_folder_stays_so_after_a_wait() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let id = fixture.message_id("m-1").await.unwrap();

    let mut config = fixture.config.clone();
    config.settings.check_interval = CheckInterval::Manual;
    crate::db::testutil::store_settings(&fixture.ctx.db, &config).await;
    let (commands, rx) = mpsc::channel(32);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let (wake, woken) = mpsc::channel(1);
    let pushed = push::Shared::default();
    let signal = Signal {
        signed_in: watch::channel(false).0,
        woken,
        pushed: Arc::clone(&pushed),
        sends: mpsc::channel(1).0.downgrade(),
    };
    let mut events = fixture.ctx.bus.subscribe();
    // A stand-in for the calendars' task, which would take the refusal below.
    let _calendars = fixture.ctx.calendars.watch(fixture.config.id).await;
    let checks = FolderChecks::default();
    let worker = actor(fixture.ctx.clone(), config, rx, settings_rx, checks, signal);
    let worker = tokio::spawn(worker);
    let mut pass = async || {
        let pass = tokio::time::timeout(A_LONG_TIME, a_pass(&mut events, true));
        pass.await.expect("a pass");
    };
    pass().await;

    // Its last try.
    fixture.act(id, ActionKind::Archive, None).await;
    let tried = fixture
        .ctx
        .db
        .write(|conn| Ok(conn.execute("UPDATE pending_actions SET attempts = 7", [])?));
    tried.await.unwrap();
    mailbox.go_away_for(&["MoveItem"]);
    mailbox.refuse("SyncFolderItems", "ErrorServerBusy");
    let trees = || mailbox.requests("SyncFolderHierarchy").len();
    let before = trees();
    let inbox = pushed
        .lock()
        .unwrap()
        .changes
        .folders
        .insert("f-inbox".into());
    assert!(inbox);
    wake.try_send(()).unwrap();
    let pace = fixture.ctx.pace.account(fixture.config.id);
    let asked_to_wait = async {
        while pace.paused().is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let asked_to_wait = tokio::time::timeout(A_LONG_TIME, asked_to_wait).await;
    asked_to_wait.expect("the server's wait");
    assert_eq!(fixture.unfinished().await[0].1, "failed");
    assert_eq!(trees(), before + 1, "the widened pass");
    // Someone checks before the wait is over.
    let check = SyncCmd::SyncNow { complete: None };
    commands.try_send(check).unwrap();
    pass().await;
    assert_eq!(trees(), before + 2, "the pass after it");
    worker.abort();
}

/// An event names another folder, and the server asks the pass that reads it
/// to wait. The pass after the wait reads the Inbox as well, so agents hear
/// that the account is up to date again. Later ones don't.
#[tokio::test]
async fn a_pass_of_another_folder_reads_the_inbox_too_after_a_wait() {
    let mailbox = Mailbox::new();
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let id = fixture.config.id;
    let mut config = fixture.config.clone();
    config.settings.check_interval = CheckInterval::Manual;
    crate::db::testutil::store_settings(&fixture.ctx.db, &config).await;
    let (commands, rx) = mpsc::channel(32);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let (wake, woken) = mpsc::channel(1);
    let pushed = push::Shared::default();
    let signal = Signal {
        signed_in: watch::channel(false).0,
        woken,
        pushed: Arc::clone(&pushed),
        sends: mpsc::channel(1).0.downgrade(),
    };
    let mut events = fixture.ctx.bus.subscribe();
    // A stand-in for the calendars' task, which would take the refusal below.
    let _calendars = fixture.ctx.calendars.watch(id).await;
    let checks = FolderChecks::default();
    let worker = actor(fixture.ctx.clone(), config, rx, settings_rx, checks, signal);
    let worker = tokio::spawn(worker);
    let mut pass = async || {
        let pass = tokio::time::timeout(A_LONG_TIME, a_pass(&mut events, true));
        pass.await.expect("a pass");
    };
    let push = || {
        let mut pushed = pushed.lock().unwrap();
        assert!(pushed.changes.folders.insert("f-junk".into()));
        wake.try_send(()).unwrap();
    };
    let caught_up = async || {
        let synced = fixture
            .ctx
            .db
            .read(|conn| repo::accounts::caught_up(conn))
            .await;
        synced.unwrap()[&id] >= fixture.ctx.sync_baseline.of(id)
    };
    let trees = || mailbox.requests("SyncFolderHierarchy").len();
    // The folders read since the first `seen` requests.
    let read_since = |seen: usize| {
        let requests = mailbox.requests("SyncFolderItems").split_off(seen);
        ["f-inbox", "f-junk"].map(|folder| {
            let named = format!(r#"Id="{folder}""#);
            requests.iter().any(|request| request.contains(&named))
        })
    };
    let requests = || mailbox.requests("SyncFolderItems").len();
    pass().await;
    assert!(caught_up().await);

    let (tree, seen) = (trees(), requests());
    mailbox.refuse("SyncFolderItems", "ErrorServerBusy");
    push();
    let pace = fixture.ctx.pace.account(id);
    let asked_to_wait = async {
        while pace.paused().is_none() || caught_up().await {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let asked_to_wait = tokio::time::timeout(A_LONG_TIME, asked_to_wait).await;
    asked_to_wait.expect("the server's wait");
    assert_eq!(read_since(seen), [false, true]);
    let seen = requests();
    // The wait ends while the device sleeps, and the worker looks again.
    crate::net::sleep_for(Duration::from_secs(24 * 3600));
    commands.try_send(SyncCmd::RunActions).unwrap();
    pass().await;
    assert_eq!(read_since(seen), [true, true]);
    assert!(caught_up().await);

    let seen = requests();
    push();
    pass().await;
    assert_eq!(read_since(seen), [false, true]);
    assert_eq!(trees(), tree, "no pass of everything");
    worker.abort();
}

/// A server that fails over the request for Sync Issues, without the fault
/// that Exchange answers with, syncs as one without that folder.
#[tokio::test]
async fn a_server_that_fails_over_sync_issues_still_syncs() {
    let mailbox = Mailbox::new();
    mailbox.fail_over(SYNC_ISSUES);
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [kept("Inbox", "Plan", false, false)]
    );
}

/// Changes wait for a server that can't be reached, however often it's tried:
/// a long outage doesn't undo them.
#[tokio::test]
async fn changes_outlast_an_exchange_server_out_of_reach() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let id = fixture.message_id("m-1").await.unwrap();
    fixture.act(id, ActionKind::Archive, None).await;

    let (port, _port_in_use) = crate::net::closed_loopback_port();
    let config = at_port(&fixture.config, port);
    let away = super::Mailbox::open(&fixture.ctx, &config).await.unwrap();
    for _ in 0..10 {
        let error = run_actions(&fixture.ctx, &config, &away, &mut false)
            .await
            .unwrap_err();
        assert!(error.never_connected(), "{error:?}");
        assert_eq!(fixture.waiting().await, [(0, 0)]);
    }
    fixture.actions().await;
    assert!(fixture.unfinished().await.is_empty());
    assert_eq!(mailbox.items_in("f-archive").len(), 1);
}
