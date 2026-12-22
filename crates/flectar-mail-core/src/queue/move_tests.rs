use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::models::{
    ActionKind, ActionTarget, ConnectionSecurity, MailConnectionSettings, PerformActionArgs,
};
use crate::{Core, config::Paths, db::testutil};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct Stored {
    uid: u32,
    message_id: String,
    flags: Vec<String>,
}

fn stored(uid: u32, message_id: &str, flags: &[&str]) -> Stored {
    Stored {
        uid,
        message_id: message_id.into(),
        flags: flags.iter().map(|flag| flag.to_string()).collect(),
    }
}

/// Mailboxes by name: the next UID and the messages. A next UID of 0 makes
/// the server refuse the mailbox for now.
type Mailboxes = BTreeMap<String, (u32, Vec<Stored>)>;

/// A server that moves and flags messages. Its SEARCH matches loosely, as
/// word-based server searches do, and returns every message.
struct Server {
    port: u16,
    mailboxes: Arc<Mutex<Mailboxes>>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn start(mailboxes: Mailboxes) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mailboxes = Arc::new(Mutex::new(mailboxes));
        let state = mailboxes.clone();
        let task = tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(tcp);
                stream.write_all(b"* OK ready\r\n").await.unwrap();
                let mut selected = String::new();
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    let (tag, command) = line.trim_end().split_once(' ').unwrap();
                    if let Some(name) = command.strip_prefix("SELECT ") {
                        let refusal = match state.lock().unwrap().get(name.trim_matches('"')) {
                            None => Some("[NONEXISTENT] Unknown Mailbox"),
                            Some((0, _)) => Some("[UNAVAILABLE] Try again later"),
                            Some(_) => None,
                        };
                        if let Some(refusal) = refusal {
                            let reply = format!("{tag} NO {refusal}\r\n");
                            stream.write_all(reply.as_bytes()).await.unwrap();
                            continue;
                        }
                    }
                    if let Some((_, target)) = command
                        .strip_prefix("UID MOVE ")
                        .and_then(|rest| rest.split_once(' '))
                        && state.lock().unwrap()[target.trim_matches('"')].0 == 0
                    {
                        let reply = format!("{tag} NO [NOPERM] Read-only mailbox\r\n");
                        stream.write_all(reply.as_bytes()).await.unwrap();
                        continue;
                    }
                    let response = respond(&mut state.lock().unwrap(), &mut selected, command);
                    stream
                        .write_all(format!("{response}{tag} OK done\r\n").as_bytes())
                        .await
                        .unwrap();
                }
            }
        });
        Self {
            port,
            mailboxes,
            task,
        }
    }

    async fn connect(&self) -> Session {
        imap::connect_with_settings(
            "127.0.0.1",
            self.port,
            imap::ImapCredentials::Password {
                user: "me".into(),
                password: "password".into(),
            },
            &MailConnectionSettings::new(ConnectionSecurity::None, ConnectionSecurity::None),
        )
        .await
        .unwrap()
    }

    fn mailbox(&self, name: &str) -> Vec<Stored> {
        self.mailboxes.lock().unwrap()[name].1.clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The untagged part of the reply to one command.
fn respond(mailboxes: &mut Mailboxes, selected: &mut String, command: &str) -> String {
    if command.starts_with("LOGIN ") {
        String::new()
    } else if command == "CAPABILITY" {
        "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n".into()
    } else if command.starts_with("LIST ") {
        mailboxes
            .keys()
            .map(|name| format!("* LIST () \"/\" \"{name}\"\r\n"))
            .collect()
    } else if let Some(name) = command.strip_prefix("SELECT ") {
        *selected = name.trim_matches('"').into();
        let (next, messages) = &mailboxes[selected.as_str()];
        format!(
            "* {} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT {next}] next\r\n",
            messages.len()
        )
    } else if command.starts_with("UID SEARCH HEADER Message-ID ") {
        let uids = mailboxes[selected.as_str()]
            .1
            .iter()
            .map(|message| format!(" {}", message.uid))
            .collect::<String>();
        format!("* SEARCH{uids}\r\n")
    } else if command == "UID SEARCH ALL" {
        let uids = mailboxes[selected.as_str()]
            .1
            .iter()
            .map(|message| format!(" {}", message.uid))
            .collect::<String>();
        format!("* SEARCH{uids}\r\n")
    } else if command == "EXPUNGE" {
        let messages = &mut mailboxes.get_mut(selected.as_str()).unwrap().1;
        messages.retain(|message| !message.flags.iter().any(|flag| flag == "\\Deleted"));
        String::new()
    } else if let Some(rest) = command.strip_prefix("UID FETCH ") {
        let (set, _) = rest.split_once(' ').unwrap();
        let messages = &mailboxes[selected.as_str()].1;
        let mut out = String::new();
        for (index, message) in messages.iter().enumerate() {
            if set.split(',').any(|uid| uid == message.uid.to_string()) {
                let header = format!(
                    "Message-ID: <{}>\r\nSubject: Plans\r\n\r\n",
                    message.message_id
                );
                out += &format!(
                    "* {} FETCH (UID {} FLAGS ({}) BODY[HEADER.FIELDS (MESSAGE-ID SUBJECT)] {{{}}}\r\n{header})\r\n",
                    index + 1,
                    message.uid,
                    message.flags.join(" "),
                    header.len()
                );
            }
        }
        out
    } else if let Some(rest) = command.strip_prefix("UID MOVE ") {
        let (uid, target) = rest.split_once(' ').unwrap();
        let source = &mut mailboxes.get_mut(selected.as_str()).unwrap().1;
        let position = source
            .iter()
            .position(|message| message.uid.to_string() == uid)
            .unwrap();
        let mut message = source.remove(position);
        let (next, messages) = mailboxes.get_mut(target.trim_matches('"')).unwrap();
        message.uid = *next;
        *next += 1;
        messages.push(message);
        String::new()
    } else if let Some(rest) = command.strip_prefix("UID STORE ") {
        let (uid, change) = rest.split_once(' ').unwrap();
        let flag = change
            .strip_prefix("+FLAGS.SILENT (")
            .and_then(|flag| flag.strip_suffix(')'))
            .unwrap();
        let messages = &mut mailboxes.get_mut(selected.as_str()).unwrap().1;
        for message in messages
            .iter_mut()
            .filter(|message| uid == "1:*" || message.uid.to_string() == uid)
        {
            message.flags.push(flag.into());
        }
        String::new()
    } else {
        panic!("unexpected command: {command}");
    }
}

#[tokio::test]
async fn undo_and_star_find_a_moved_message_before_its_mailbox_syncs() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, message_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, message_id) =
                testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [message_id],
            )?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                message_id,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        (
            "Archive".into(),
            (
                10,
                vec![
                    stored(3, "notes@test.dev", &[]),
                    stored(4, "plans@test.dev", &["\\Deleted"]),
                ],
            ),
        ),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };
    let states = || {
        core.db.read(|conn| {
            let mut statement =
                conn.prepare("SELECT kind, state FROM pending_actions ORDER BY id")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })
    };

    perform(ActionKind::Archive).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("Archive").last(),
        Some(&stored(10, "plans@test.dev", &[]))
    );

    // The archive already ran, so the server's copy has a UID this device
    // has not seen yet.
    assert!(core.undo_last().await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(server.mailbox("INBOX"), [stored(6, "plans@test.dev", &[])]);
    assert_eq!(
        server.mailbox("Archive"),
        [
            stored(3, "notes@test.dev", &[]),
            stored(4, "plans@test.dev", &["\\Deleted"]),
        ]
    );

    perform(ActionKind::Star).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("INBOX"),
        [stored(6, "plans@test.dev", &["\\Flagged"])]
    );
    assert_eq!(
        states().await.unwrap(),
        [
            ("archive".into(), "done".into()),
            ("move".into(), "done".into()),
            ("star".into(), "done".into()),
        ]
    );
    let row = core
        .db
        .read(move |conn| repo::messages::get_row(conn, message_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.folder_id, Some(1));
}

/// A notice's Undo takes back just its gesture: an archive still waiting
/// never reaches the server, one the server has goes back, and the star
/// given before it stays.
#[tokio::test]
async fn undoing_a_gesture_takes_back_only_its_own_actions() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, message_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, message_id) =
                testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [message_id],
            )?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                message_id,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        ("Archive".into(), (10, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };
    let folder = || {
        core.db
            .read(move |conn| repo::messages::get_row(conn, message_id))
    };

    // Taken back before it ran: nothing reaches the server.
    let archived = perform(ActionKind::Archive).await.unwrap().action_ids;
    assert!(core.undo_actions(archived.clone()).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(server.mailbox("INBOX"), [stored(5, "plans@test.dev", &[])]);
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(1));
    // Taken back once, there is nothing left to take back.
    assert!(!core.undo_actions(archived).await.unwrap());

    // Starred, then archived on the server: undoing the archive brings the
    // message back, still starred.
    perform(ActionKind::Star).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    let archived = perform(ActionKind::Archive).await.unwrap().action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("INBOX").is_empty());
    assert!(core.undo_actions(archived).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("INBOX"),
        [stored(6, "plans@test.dev", &["\\Flagged"])]
    );
    assert!(
        server
            .mailbox("Archive")
            .iter()
            .all(|message| message.flags.contains(&"\\Deleted".to_string()))
    );
    assert_eq!(folder().await.unwrap().unwrap().folder_id, Some(1));
}

/// A star given just before an archive, with both still waiting, reaches the
/// message where the server still has it: the archive's local move must not
/// send the star to the Archive mailbox, where the message isn't yet.
#[tokio::test]
async fn a_star_waiting_before_an_archive_reaches_the_message() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, message_id) =
                testutil::seed_message(conn, "alice@test.dev", "Plans", false);
            conn.execute(
                "UPDATE messages SET uid = 5, message_id = 'plans@test.dev' WHERE id = ?1",
                [message_id],
            )?;
            Ok((repo::accounts::get_config(conn, 1)?.unwrap(), thread_id))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        ("INBOX".into(), (6, vec![stored(5, "plans@test.dev", &[])])),
        ("Archive".into(), (10, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };

    perform(ActionKind::Star).await.unwrap();
    perform(ActionKind::Archive).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("INBOX").is_empty());
    assert_eq!(
        server.mailbox("Archive"),
        [stored(10, "plans@test.dev", &["\\Flagged"])]
    );
}

#[tokio::test]
async fn blocking_a_sender_moves_their_inbox_mail_to_spam_until_undone() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, sale, friend) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Junk', 'spam', 7);",
            )?;
            let seed = |from: &str, uid: i64, message_id: &str| {
                let (_, id) = testutil::seed_message(conn, from, "Hello", false);
                conn.execute(
                    "UPDATE messages SET uid = ?2, message_id = ?3 WHERE id = ?1",
                    rusqlite::params![id, uid, message_id],
                )
                .map(|_| id)
            };
            let sale = seed("Deals@Shop.test", 5, "sale@shop.test")?;
            let friend = seed("friend@test.dev", 6, "hi@test.dev")?;
            Ok((repo::accounts::get_config(conn, 1)?.unwrap(), sale, friend))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::from([
        (
            "INBOX".into(),
            (
                8,
                vec![
                    stored(5, "sale@shop.test", &[]),
                    stored(6, "hi@test.dev", &[]),
                    stored(7, "again@shop.test", &[]),
                ],
            ),
        ),
        ("Junk".into(), (1, Vec::new())),
    ]))
    .await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let folder = |id| {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().folder_id))
    };

    let offer = core.block_offer(" Deals@Shop.test").await.unwrap().unwrap();
    assert_eq!(offer.address, "deals@shop.test");
    assert_eq!(offer.inbox_count, 1);
    assert!(core.block_offer("Deals").await.unwrap().is_none());
    let blocked = core.block_sender("Deals@Shop.test").await.unwrap();
    assert_eq!(blocked.address, "deals@shop.test");
    assert_eq!(blocked.moved, 1);
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder(sale).await.unwrap(), Some(2));
    assert_eq!(folder(friend).await.unwrap(), Some(1));
    assert_eq!(
        server
            .mailbox("INBOX")
            .into_iter()
            .map(|stored| stored.message_id)
            .collect::<Vec<_>>(),
        ["hi@test.dev", "again@shop.test"]
    );
    assert_eq!(server.mailbox("Junk").len(), 1);

    // Their next message, as sync stores it, follows the first.
    let again = core
        .db
        .write(|conn| {
            let (_, again) = testutil::seed_message(conn, "deals@shop.test", "Again", false);
            conn.execute(
                "UPDATE messages SET uid = 7, message_id = 'again@shop.test' WHERE id = ?1",
                [again],
            )?;
            let tx = conn.transaction()?;
            assert!(crate::turn_away(&tx, again)?);
            tx.commit()?;
            Ok(again)
        })
        .await
        .unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder(again).await.unwrap(), Some(2));
    assert_eq!(server.mailbox("INBOX"), [stored(6, "hi@test.dev", &[])]);
    assert_eq!(server.mailbox("Junk").len(), 2);

    // Undo takes back the block's own move, and the block.
    assert!(core.undo_actions(blocked.action_ids).await.unwrap());
    core.unblock_sender("Deals@Shop.test").await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder(sale).await.unwrap(), Some(1));
    assert_eq!(folder(again).await.unwrap(), Some(2));
    assert!(core.blocked_senders().await.unwrap().is_empty());
    assert_eq!(
        server
            .mailbox("INBOX")
            .into_iter()
            .map(|stored| stored.message_id)
            .collect::<Vec<_>>(),
        ["hi@test.dev", "sale@shop.test"]
    );
}

/// A draft written on an IMAP account is only on this device. Move to trash,
/// its Undo and Archive change it here, also if the server has no such mailbox.
#[tokio::test]
async fn a_draft_the_server_does_not_have_moves_to_trash_and_back() {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, thread_id, draft_id) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Drafts', 'drafts', 7), (3, 1, 'Trash', 'trash', 7),
                          (4, 1, 'Archive', 'archive', 7);",
            )?;
            let (thread_id, draft_id) =
                testutil::seed_message(conn, "me@mail.example", "Plans", false);
            // As the composer saves it: no UID and no Message-ID.
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = 2,
                        uid = NULL, message_id = NULL
                 WHERE id = ?1",
                [draft_id],
            )?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok((
                repo::accounts::get_config(conn, 1)?.unwrap(),
                thread_id,
                draft_id,
            ))
        })
        .await
        .unwrap();
    let server = Server::start(BTreeMap::new()).await;
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    let perform = |kind| {
        core.perform_action(PerformActionArgs {
            kind,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
    };
    let folder = || {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().folder_id))
    };

    let trashed = perform(ActionKind::Trash).await.unwrap().action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(3));

    assert!(core.undo_actions(trashed).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(2));

    perform(ActionKind::Archive).await.unwrap();
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(4));

    let states = core
        .db
        .read(|conn| {
            let mut statement =
                conn.prepare("SELECT kind, state FROM pending_actions ORDER BY id")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(
        states,
        [
            ("trash".into(), "done".into()),
            ("move".into(), "done".into()),
            ("archive".into(), "done".into()),
        ]
    );
}

/// An IMAP account with the Drafts, Trash and Projects mailboxes, and a stub
/// server that has `mailboxes`.
async fn draft_account(mailboxes: Mailboxes) -> (tempfile::TempDir, Core, AccountConfig, Server) {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let config = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Drafts', 'drafts', 7), (3, 1, 'Trash', 'trash', 7),
                          (5, 1, 'Projects', NULL, 7);",
            )?;
            Ok(repo::accounts::get_config(conn, 1)?.unwrap())
        })
        .await
        .unwrap();
    let server = Server::start(mailboxes).await;
    (temp, core, config, server)
}

/// The conversations in a view of the mail list.
async fn listed(core: &Core, view: crate::models::View) -> usize {
    core.list_threads(view, None, None, None, None, (None, 10))
        .await
        .unwrap()
        .threads
        .len()
}

/// (kind, state, last error) of each queued move, oldest first.
async fn queued_moves(core: &Core) -> Vec<(String, String, Option<String>)> {
    core.db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT kind, state, last_error FROM pending_actions
                 WHERE kind IN ('archive','unarchive','trash','spam','not_spam','move')
                 ORDER BY id",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

/// The user writes a new draft on an IMAP account, which keeps it on this
/// device. Move to trash of its conversation, a move of the message to a
/// folder, and the Undo of each stay done after the queue runs. The draft is
/// where the user put it.
#[tokio::test]
async fn a_new_draft_from_the_composer_moves_to_trash_and_to_a_folder() {
    use crate::models::{ActionParams, Address, SaveDraftArgs, View};
    let (_temp, core, config, server) = draft_account(BTreeMap::new()).await;
    let draft_id = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: 1,
            from: None,
            to: vec![Address {
                name: Some("Alice".into()),
                email: "alice@mail.example".into(),
            }],
            cc: vec![],
            bcc: vec![],
            subject: "Plans for Monday".into(),
            body_text: "Not finished".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    let thread_id = core
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().thread_id))
        .await
        .unwrap()
        .expect("a draft is in a conversation");
    assert_eq!(listed(&core, View::Drafts).await, 1);
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();
    // A row of a conversation, and a row of one message, as the list groups
    // its mail.
    let conversation = || ActionTarget::Threads(vec![thread_id]);
    let message = || ActionTarget::Messages(vec![draft_id]);
    let perform = |kind, target, target_folder_id: Option<i64>| {
        core.perform_action(PerformActionArgs {
            kind,
            target,
            params: target_folder_id.map(|id| ActionParams {
                target_folder_id: Some(id),
                ..Default::default()
            }),
        })
    };
    let folder = || {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().folder_id))
    };

    let trashed = perform(ActionKind::Trash, conversation(), None)
        .await
        .unwrap()
        .action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(3));
    assert_eq!(listed(&core, View::Drafts).await, 0);
    assert_eq!(listed(&core, View::Trash).await, 1);

    assert!(core.undo_actions(trashed).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(2));
    assert_eq!(listed(&core, View::Drafts).await, 1);
    assert_eq!(listed(&core, View::Trash).await, 0);

    let moved = perform(ActionKind::Move, message(), Some(5))
        .await
        .unwrap()
        .action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(5));
    assert_eq!(listed(&core, View::Drafts).await, 0);

    assert!(core.undo_actions(moved).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(folder().await.unwrap(), Some(2));
    assert_eq!(listed(&core, View::Drafts).await, 1);

    let done = |kind: &str| (kind.to_string(), "done".to_string(), None);
    assert_eq!(
        queued_moves(&core).await,
        [done("trash"), done("move"), done("move"), done("move")]
    );
}

/// A draft that the server has, also one the user opened here, goes to the
/// server's Trash, and its Undo puts it back in the server's Drafts.
#[tokio::test]
async fn a_draft_the_server_has_moves_to_trash_on_the_server() {
    let (_temp, core, config, server) = draft_account(BTreeMap::from([
        (
            "Drafts".into(),
            (6, vec![stored(5, "monday@mail.example", &["\\Draft"])]),
        ),
        ("Trash".into(), (20, vec![])),
    ]))
    .await;
    let (thread_id, draft_id) = core
        .db
        .write(|conn| {
            let (thread_id, draft_id) =
                testutil::seed_message(conn, "me@mail.example", "Plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = 2,
                        uid = 5, message_id = 'monday@mail.example'
                 WHERE id = ?1",
                [draft_id],
            )?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok((thread_id, draft_id))
        })
        .await
        .unwrap();
    let mut session = server.connect().await;
    let ctx = core.sync_ctx();

    let trashed = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
        .await
        .unwrap()
        .action_ids;
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert!(server.mailbox("Drafts").is_empty());
    assert_eq!(
        server.mailbox("Trash"),
        [stored(20, "monday@mail.example", &["\\Draft"])]
    );
    let folder = || {
        core.db
            .read(move |conn| Ok(repo::messages::get_row(conn, draft_id)?.unwrap().folder_id))
    };
    assert_eq!(folder().await.unwrap(), Some(3));

    assert!(core.undo_actions(trashed).await.unwrap());
    execute_due(&ctx, &config, &mut session).await.unwrap();
    assert_eq!(
        server.mailbox("Drafts"),
        [stored(6, "monday@mail.example", &["\\Draft"])]
    );
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(folder().await.unwrap(), Some(2));

    let done = |kind: &str| (kind.to_string(), "done".to_string(), None);
    assert_eq!(queued_moves(&core).await, [done("trash"), done("move")]);
}

/// A draft made here with a Message-ID, in `folder_id`, and no UID: one
/// another device's cancelled send left here, or one a JMAP account uploaded
/// before it changed to IMAP. Returns its conversation and its id.
async fn draft_with_message_id(
    core: &Core,
    message_id: &'static str,
    folder_id: i64,
) -> (i64, i64) {
    core.db
        .write(move |conn| {
            let (thread_id, draft_id) =
                testutil::seed_message(conn, "me@mail.example", "Plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, is_outgoing = 1, folder_id = ?2,
                        uid = NULL, message_id = ?3
                 WHERE id = ?1",
                rusqlite::params![draft_id, folder_id, message_id],
            )?;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [draft_id],
            )?;
            Ok((thread_id, draft_id))
        })
        .await
        .unwrap()
}

/// Trash the conversation, run the queue, and return the state of the move
/// and the draft's folder.
async fn trash_and_run(
    core: &Core,
    config: &AccountConfig,
    session: &mut Session,
    (thread_id, draft_id): (i64, i64),
) -> (String, Option<i64>) {
    let trashed = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Threads(vec![thread_id]),
            params: None,
        })
        .await
        .unwrap()
        .action_ids;
    execute_due(&core.sync_ctx(), config, session)
        .await
        .unwrap();
    core.db
        .read(move |conn| {
            let state = repo::actions::get(conn, trashed[0])?.unwrap().state;
            let folder = repo::messages::get_row(conn, draft_id)?.unwrap().folder_id;
            Ok((state, folder))
        })
        .await
        .unwrap()
}

/// A draft with a Message-ID may have a copy on the server, which a sync has
/// not linked yet: the copy moves to the server's Trash. Without a copy, the
/// draft moves on this device only.
#[tokio::test]
async fn a_draft_with_a_message_id_moves_its_server_copy_if_there_is_one() {
    let (_temp, core, config, server) = draft_account(BTreeMap::from([
        (
            "Drafts".into(),
            (
                7,
                vec![
                    stored(5, "other@mail.example", &[]),
                    stored(6, "plans@mail.example", &["\\Draft"]),
                ],
            ),
        ),
        ("Trash".into(), (1, vec![])),
    ]))
    .await;
    let uploaded = draft_with_message_id(&core, "plans@mail.example", 2).await;
    let kept = draft_with_message_id(&core, "kept@mail.example", 2).await;
    let mut session = server.connect().await;

    assert_eq!(
        trash_and_run(&core, &config, &mut session, uploaded).await,
        ("done".into(), Some(3))
    );
    assert_eq!(
        server.mailbox("Drafts"),
        [stored(5, "other@mail.example", &[])]
    );
    assert_eq!(
        server.mailbox("Trash"),
        [stored(1, "plans@mail.example", &["\\Draft"])]
    );

    assert_eq!(
        trash_and_run(&core, &config, &mut session, kept).await,
        ("done".into(), Some(3))
    );
    assert_eq!(
        server.mailbox("Drafts"),
        [stored(5, "other@mail.example", &[])]
    );
    assert_eq!(server.mailbox("Trash").len(), 1);
}

/// The server's word on a draft's mailbox decides: one it doesn't have holds
/// no copy, so the draft moves on this device only. One it refuses for now
/// may hold one, so the move fails and the draft stays where it was.
#[tokio::test]
async fn a_draft_moves_on_this_device_only_if_the_server_has_no_mailbox_for_it() {
    let (_temp, core, config, server) = draft_account(BTreeMap::from([
        ("Drafts".into(), (0, vec![])),
        ("Trash".into(), (1, vec![])),
    ]))
    .await;
    let before = server.mailboxes.lock().unwrap().clone();
    // Projects is a folder here that the server doesn't list.
    let unlisted = draft_with_message_id(&core, "projects@mail.example", 5).await;
    let refused = draft_with_message_id(&core, "plans@mail.example", 2).await;
    let mut session = server.connect().await;

    assert_eq!(
        trash_and_run(&core, &config, &mut session, unlisted).await,
        ("done".into(), Some(3))
    );
    assert_eq!(
        trash_and_run(&core, &config, &mut session, refused).await,
        ("failed".into(), Some(2))
    );
    assert_eq!(*server.mailboxes.lock().unwrap(), before);
}

/// An account with Plans and Notes in its Trash, and Plans moved from there
/// to Projects, whose next UID is `projects`. Returns Plans and its move.
async fn taken_out_of_trash(
    projects: u32,
) -> (tempfile::TempDir, Core, AccountConfig, Server, (i64, i64)) {
    let (temp, core, config, server) = draft_account(BTreeMap::from([
        (
            "Trash".into(),
            (
                7,
                vec![
                    stored(5, "plans@test.dev", &[]),
                    stored(6, "notes@test.dev", &[]),
                ],
            ),
        ),
        ("Projects".into(), (projects, vec![])),
    ]))
    .await;
    let plans = core
        .db
        .write(|conn| {
            let mut ids = Vec::new();
            for (uid, name) in [(5, "plans"), (6, "notes")] {
                let (_, id) = testutil::seed_message(conn, "alice@test.dev", name, false);
                conn.execute(
                    "UPDATE messages SET folder_id = 3, uid = ?2, message_id = ?3 WHERE id = ?1",
                    rusqlite::params![id, uid, format!("{name}@test.dev")],
                )?;
                ids.push(id);
            }
            Ok(ids[0])
        })
        .await
        .unwrap();
    let moved = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target: ActionTarget::Messages(vec![plans]),
            params: Some(crate::models::ActionParams {
                target_folder_id: Some(5),
                ..Default::default()
            }),
        })
        .await
        .unwrap()
        .action_ids;
    (temp, core, config, server, (plans, moved[0]))
}

/// Run the queue until nothing in it is due.
async fn run_queue(core: &Core, config: &AccountConfig, session: &mut Session) {
    while execute_due(&core.sync_ctx(), config, session)
        .await
        .unwrap()
        .due_remaining
    {}
}

/// The state and last error of an action.
async fn outcome(core: &Core, action: i64) -> (String, Option<String>) {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, last_error FROM pending_actions WHERE id = ?1",
                [action],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap()
}

/// A message taken out of Trash is still there on the server while its move
/// waits for the next try, so Empty Trash waits too, and goes right after it
/// (#1336).
#[tokio::test]
async fn empty_trash_waits_for_a_move_out_of_trash() {
    let (_temp, core, config, server, (plans, moved)) = taken_out_of_trash(10).await;
    let mut session = server.connect().await;
    core.db
        .write(move |conn| {
            repo::actions::bump_attempt(conn, moved, now_ms() + 60_000, "server busy")
        })
        .await
        .unwrap();
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids;
    run_queue(&core, &config, &mut session).await;
    assert_eq!(server.mailbox("Trash").len(), 2);
    // Asked for again, the new one waits in its place.
    let first = emptied[0];
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids;
    assert_eq!(outcome(&core, first).await.0, "cancelled");
    run_queue(&core, &config, &mut session).await;
    assert_eq!(server.mailbox("Trash").len(), 2);

    core.db
        .write(move |conn| repo::actions::expedite(conn, moved))
        .await
        .unwrap();
    run_queue(&core, &config, &mut session).await;
    assert_eq!(
        server.mailbox("Projects"),
        [stored(10, "plans@test.dev", &[])]
    );
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(outcome(&core, moved).await.0, "done");
    assert_eq!(outcome(&core, emptied[0]).await.0, "done");
    let left: Vec<i64> = core
        .db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT id FROM messages")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(left, [plans]);
}

/// A move out of Trash that the server refuses puts the message back in
/// Trash. The Empty Trash due with it fails too, for the same reason, and
/// deletes nothing until the user asks again.
#[tokio::test]
async fn empty_trash_fails_with_a_move_out_of_trash() {
    let (_temp, core, config, server, (plans, moved)) = taken_out_of_trash(0).await;
    let mut session = server.connect().await;
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(server.mailbox("Trash").len(), 2);
    let refused = outcome(&core, moved).await;
    assert_eq!(refused.0, "failed");
    assert!(refused.1.as_ref().unwrap().contains("Read-only"));
    assert_eq!(outcome(&core, emptied[0]).await, refused);
    let row = core
        .db
        .read(move |conn| repo::messages::get_row(conn, plans))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.folder_id, Some(3));

    let again = core.empty_trash(Some(1)).await.unwrap().action_ids;
    run_queue(&core, &config, &mut session).await;
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(outcome(&core, again[0]).await.0, "done");
}

/// Trips in the Inbox, moved to Trash.
async fn delete_trips(core: &Core, server: &Server) -> (i64, i64) {
    let inbox = (5, vec![stored(4, "trips@test.dev", &[])]);
    server
        .mailboxes
        .lock()
        .unwrap()
        .insert("INBOX".into(), inbox);
    let trips = core
        .db
        .write(|conn| {
            let (_, id) = testutil::seed_message(conn, "alice@test.dev", "trips", false);
            conn.execute(
                "UPDATE messages SET folder_id = 1, uid = 4, message_id = 'trips@test.dev'
                 WHERE id = ?1",
                [id],
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    let deleted = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Trash,
            target: ActionTarget::Messages(vec![trips]),
            params: None,
        })
        .await
        .unwrap()
        .action_ids;
    (trips, deleted[0])
}

fn message_ids(server: &Server, mailbox: &str) -> Vec<String> {
    let mail = server.mailbox(mailbox).into_iter();
    mail.map(|message| message.message_id).collect()
}

async fn folder_of(core: &Core, message: i64) -> Option<i64> {
    core.db
        .read(move |conn| Ok(repo::messages::get_row(conn, message)?.and_then(|row| row.folder_id)))
        .await
        .unwrap()
}

/// Offline, the user takes a message out of Trash, empties Trash and deletes
/// another message. Back online, these run in that order, so the message
/// deleted last stays in Trash, on the server and here.
#[tokio::test]
async fn empty_trash_spares_mail_deleted_after_it_offline() {
    let (_temp, core, config, server, (_, moved)) = taken_out_of_trash(10).await;
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    let (trips, deleted) = delete_trips(&core, &server).await;
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(message_ids(&server, "Trash"), ["trips@test.dev"]);
    assert_eq!(message_ids(&server, "Projects"), ["plans@test.dev"]);
    assert_eq!(folder_of(&core, trips).await, Some(3));
    for action in [moved, emptied, deleted] {
        assert_eq!(outcome(&core, action).await.0, "done");
    }
}

/// While Empty Trash waits for a move that is tried again later, the user
/// deletes another message. Empty Trash would delete that too, so it ends and
/// says why, and the user can ask again. Undo of the delete is safe from it.
#[tokio::test]
async fn empty_trash_ends_when_mail_is_deleted_while_it_waits() {
    let (_temp, core, config, server, (_, moved)) = taken_out_of_trash(10).await;
    let mut session = server.connect().await;
    core.db
        .write(move |conn| {
            repo::actions::bump_attempt(conn, moved, now_ms() + 60_000, "server busy")
        })
        .await
        .unwrap();
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    run_queue(&core, &config, &mut session).await;
    let mut events = core.bus.subscribe();
    let (trips, deleted) = delete_trips(&core, &server).await;
    run_queue(&core, &config, &mut session).await;

    let (state, why) = outcome(&core, emptied).await;
    assert_eq!(state, "failed");
    assert!(why.as_ref().unwrap().contains("Empty Trash again"));
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::ActionState {
            action_id, error, ..
        } = event
            && action_id == emptied
        {
            assert_eq!(error, why);
            told = true;
        }
    }
    assert!(told, "the UI hears of it");
    core.db
        .write(move |conn| repo::actions::expedite(conn, moved))
        .await
        .unwrap();
    run_queue(&core, &config, &mut session).await;
    let trash = ["notes@test.dev", "trips@test.dev"];
    assert_eq!(message_ids(&server, "Trash"), trash);

    // Undo of the delete, and then Empty Trash again.
    assert!(core.undo_actions(vec![deleted]).await.unwrap());
    let again = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    run_queue(&core, &config, &mut session).await;
    assert_eq!(outcome(&core, again).await.0, "done");
    assert!(server.mailbox("Trash").is_empty());
    assert_eq!(message_ids(&server, "INBOX"), ["trips@test.dev"]);
    assert_eq!(folder_of(&core, trips).await, Some(1));
}

/// Undo takes back a move out of Trash that hasn't run yet, so the message is
/// in Trash again. The Empty Trash that waited for the move would delete it, so
/// it ends, and the user can ask again.
#[tokio::test]
async fn empty_trash_ends_when_undo_puts_a_message_back() {
    let (_temp, core, config, server, (plans, moved)) = taken_out_of_trash(10).await;
    let emptied = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    assert!(core.undo_actions(vec![moved]).await.unwrap());
    let mut session = server.connect().await;
    run_queue(&core, &config, &mut session).await;

    assert_eq!(
        message_ids(&server, "Trash"),
        ["plans@test.dev", "notes@test.dev"]
    );
    assert_eq!(folder_of(&core, plans).await, Some(3));
    assert_eq!(outcome(&core, moved).await.0, "cancelled");
    assert_eq!(outcome(&core, emptied).await.0, "failed");

    let again = core.empty_trash(Some(1)).await.unwrap().action_ids[0];
    run_queue(&core, &config, &mut session).await;
    assert_eq!(outcome(&core, again).await.0, "done");
    assert!(server.mailbox("Trash").is_empty());
}
