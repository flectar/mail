//! Archiving a conversation together with the answer to it.

use super::*;
use crate::db::testutil;
use crate::models::{QueueSendArgs, QueueSendResult};
use crate::{Paths, SendPermission};

const INBOX: i64 = 1;
const ARCHIVE: i64 = 2;
const PROJECTS: i64 = 5;
const TRASH: i64 = 6;

/// A started app with an account and a conversation in its Inbox, to which a
/// reply is written.
struct Answer {
    temp: tempfile::TempDir,
    core: Core,
    thread: i64,
    message: i64,
    draft: i64,
}

fn args(draft_id: i64) -> QueueSendArgs {
    QueueSendArgs {
        draft_id,
        send_at: None,
        remind_at: None,
    }
}

/// A message of the conversation `thread` in `folder`.
fn add_message(conn: &Connection, thread: i64, from: &str, folder: i64) -> i64 {
    conn.execute(
        "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
                               from_addr, date, is_read, is_automated, is_draft, is_outgoing)
         SELECT ?1, 1, ?3, 7000 + MAX(id), 'more-' || MAX(id), 'Re: Plan', ?2, 2000, 0, 0, 0,
                ?2 = 'me@test.dev'
         FROM messages",
        params![thread, from, folder],
    )
    .unwrap();
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT OR IGNORE INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
        [id, folder],
    )
    .unwrap();
    id
}

impl Answer {
    async fn begin() -> Self {
        Self::begin_at("imap").await
    }

    /// `kind` is the account's protocol.
    async fn begin_at(kind: &'static str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        testutil::sorted_after_start(&core).await;
        let (thread, message, draft) = core
            .db
            .write(move |conn| {
                testutil::seed_account(conn);
                conn.execute_batch(match kind {
                    "gmail" => "UPDATE accounts SET mail_protocol = 'gmail', provider = 'gmail'",
                    "jmap" => {
                        "UPDATE accounts SET mail_protocol = 'jmap',
                                             jmap_url = 'https://mail.test.dev'"
                    }
                    "exchange" => {
                        "UPDATE accounts SET mail_protocol = 'exchange',
                                             ews_url = 'https://mail.test.dev/EWS/Exchange.asmx'"
                    }
                    "graph" => {
                        "UPDATE accounts SET mail_protocol = 'graph', provider = 'microsoft',
                                             auth_kind = 'oauth2'"
                    }
                    "pop3" => "UPDATE accounts SET mail_protocol = 'pop3'",
                    _ => "",
                })?;
                conn.execute_batch(
                    "INSERT INTO folders (id, account_id, path, role)
                     VALUES (2, 1, 'Archive', 'archive'), (3, 1, 'Sent', 'sent'),
                            (4, 1, 'Drafts', 'drafts'), (5, 1, 'Projects', NULL),
                            (6, 1, 'Trash', 'trash');",
                )?;
                if kind == "jmap" {
                    // A folder without one isn't on the server.
                    conn.execute("UPDATE folders SET jmap_id = 'mailbox-' || id", [])?;
                }
                let account = repo::accounts::get_config(conn, 1)?.unwrap();
                repo::sender_identities::ensure_primary(conn, &account)?;
                let (thread, message) = testutil::seed_message(conn, "a@test.dev", "Plan", false);
                conn.execute(
                    "INSERT OR IGNORE INTO message_folders (message_id, folder_id) VALUES (?1, 1)",
                    [message],
                )?;
                if kind == "gmail" {
                    conn.execute("UPDATE threads SET gm_thrid = 100 WHERE id = ?1", [thread])?;
                    conn.execute(
                        "UPDATE messages SET gm_msgid = 100 WHERE id = ?1",
                        [message],
                    )?;
                }
                let draft = add_message(conn, thread, "me@test.dev", 4);
                conn.execute(
                    "UPDATE messages SET is_draft = 1, uid = NULL,
                            to_json = '[{\"email\":\"a@test.dev\"}]' WHERE id = ?1",
                    [draft],
                )?;
                Ok((thread, message, draft))
            })
            .await
            .unwrap();
        Self {
            temp,
            core,
            thread,
            message,
            draft,
        }
    }

    /// The app closes and starts again.
    async fn restart(self) -> Self {
        let Self {
            temp,
            core,
            thread,
            message,
            draft,
        } = self;
        drop(core);
        let core = Core::start_mail_ui(Paths::for_tests(temp.path()))
            .await
            .unwrap();
        Self {
            temp,
            core,
            thread,
            message,
            draft,
        }
    }

    async fn write<T: Send + 'static>(
        &self,
        change: impl FnOnce(&Connection) -> Result<T> + Send + 'static,
    ) -> T {
        self.core.db.write(move |conn| change(conn)).await.unwrap()
    }

    async fn no_time_to_undo(&self) {
        self.write(|conn| {
            let mut settings = repo::settings::get(conn)?;
            settings.undo_send_seconds = 0;
            repo::settings::set(conn, &settings)
        })
        .await;
    }

    async fn wish(&self) -> ArchiveAnswered {
        self.core
            .archive_answered(self.thread, Some(self.message), false, ArchiveFrom::Inbox)
            .await
            .unwrap()
            .unwrap()
    }

    async fn send(&self, wish: ArchiveAnswered) -> QueueSendResult {
        self.core
            .queue_send_and_archive(args(self.draft), false, Some(wish))
            .await
            .unwrap()
    }

    async fn state(&self, send: i64, state: &'static str) {
        self.write(move |conn| repo::actions::set_state(conn, send, state, None))
            .await;
    }

    async fn folder_of(&self, message: i64) -> i64 {
        self.core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT folder_id FROM messages WHERE id = ?1",
                    [message],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The folder of the answered message.
    async fn folder(&self) -> i64 {
        self.folder_of(self.message).await
    }

    /// The queued changes to the answered message, as kind and state.
    async fn changes(&self) -> Vec<(String, String)> {
        let message = self.message;
        self.core
            .db
            .read(move |conn| {
                Ok(conn
                    .prepare(
                        "SELECT kind, state FROM pending_actions WHERE message_id = ?1 ORDER BY id",
                    )?
                    .query_map([message], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }

    /// Waits until no send has anything left to do for its conversation.
    async fn all_end(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !self.write(unfinished).await.is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the sends end");
    }

    /// Waits until the app has done by itself what the sends' ends ask for.
    async fn moves_to(&self, folder: i64) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while self.folder().await != folder {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the conversation moves");
    }
}

fn change(kind: &str, state: &str) -> (String, String) {
    (kind.into(), state.into())
}

#[tokio::test]
async fn the_conversation_goes_with_the_answer_and_comes_back_with_undo() {
    for kind in ["imap", "gmail", "jmap", "exchange", "graph", "pop3"] {
        let answer = Answer::begin_at(kind).await;
        let mut events = answer.core.bus.subscribe();
        let sent = answer.send(answer.wish().await).await;
        assert_eq!(answer.folder().await, ARCHIVE, "{kind}");
        assert_eq!(
            answer
                .core
                .archived_with(sent.action_id)
                .await
                .unwrap()
                .map(|actions| actions.len()),
            Some(1),
            "{kind}"
        );
        let mut told = false;
        while let Ok(event) = events.try_recv() {
            told |= matches!(event, CoreEvent::MailUpdated { thread_ids }
                             if thread_ids.contains(&answer.thread));
        }
        assert!(told, "{kind}");

        assert!(answer.core.cancel_send(sent.action_id).await.unwrap());
        assert_eq!(answer.folder().await, INBOX, "{kind}");
        assert_eq!(
            answer.changes().await,
            [change("archive", "cancelled")],
            "{kind}"
        );
        let left = answer.core.archived_with(sent.action_id).await.unwrap();
        assert_eq!(left, None, "{kind}");
    }
}

#[tokio::test]
async fn undo_moves_back_what_the_server_has_archived_already() {
    for kind in ["imap", "gmail", "jmap", "exchange", "graph"] {
        // An IMAP server with MOVE or UIDPLUS tells the number the message has
        // in Archive, and another doesn't.
        for uid in [None, Some(77)] {
            let answer = Answer::begin_at(kind).await;
            let sent = answer.send(answer.wish().await).await;
            let message = answer.message;
            answer
                .write(move |conn| {
                    conn.execute(
                        "UPDATE pending_actions SET state = 'done' WHERE kind = 'archive'",
                        [],
                    )?;
                    conn.execute(
                        "UPDATE messages SET uid = ?2 WHERE id = ?1",
                        params![message, uid],
                    )?;
                    Ok(())
                })
                .await;

            assert!(answer.core.cancel_send(sent.action_id).await.unwrap());
            assert_eq!(answer.folder().await, INBOX, "{kind} {uid:?}");
            assert_eq!(
                answer.changes().await,
                [change("archive", "done"), change("move", "pending")],
                "{kind} {uid:?}"
            );
            let (from, known): (i64, Option<i64>) = answer
                .write(|conn| {
                    Ok(conn.query_row(
                        "SELECT json_extract(payload, '$.srcFolderId'),
                                json_extract(payload, '$.srcUid')
                         FROM pending_actions WHERE kind = 'move'",
                        [],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?)
                })
                .await;
            assert_eq!((from, known), (ARCHIVE, uid), "{kind} {uid:?}");
        }
    }
}

impl Answer {
    /// The archive's action, and when it and the send are due.
    async fn times(&self, send: i64) -> (i64, i64, i64) {
        self.write(move |conn| {
            Ok(conn.query_row(
                "SELECT archive.id, archive.not_before, send.not_before
                 FROM pending_actions archive JOIN pending_actions send ON send.id = ?1
                 WHERE archive.kind = 'archive'",
                [send],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .await
    }
}

/// The server hears of the archive no sooner than of the message, and at once
/// with it when that goes out early.
#[tokio::test]
async fn the_archive_is_not_due_before_the_message() {
    for kind in ["imap", "gmail", "jmap", "exchange", "graph", "pop3"] {
        let answer = Answer::begin_at(kind).await;
        let send = answer.send(answer.wish().await).await.action_id;
        let (_, archived, sent) = answer.times(send).await;
        assert!(archived > now_ms(), "{kind}");
        assert!(archived >= sent, "{kind}: {archived} {sent}");

        assert!(answer.core.send_now(send).await.unwrap());
        let (_, archived, sent) = answer.times(send).await;
        assert!(archived <= now_ms() && archived >= sent, "{kind}");
    }
}

/// While the archive waits, a sync that finds the mail in the Inbox leaves it
/// archived here, and what is done with the mail next waits for the archive.
#[tokio::test]
async fn an_archive_that_waits_holds_its_place() {
    for kind in ["imap", "gmail", "jmap", "exchange", "graph"] {
        let answer = Answer::begin_at(kind).await;
        let send = answer.send(answer.wish().await).await.action_id;
        let (archive, due, _) = answer.times(send).await;
        let (thread, message) = (answer.thread, answer.message);
        answer
            .core
            .db
            .write(move |conn| {
                assert!(repo::actions::has_active_move_from(conn, message, INBOX)?);
                assert!(repo::actions::has_pending_for_message(conn, message)?);
                let guards = repo::actions::jmap_reconciliation_guards(conn, message)?;
                assert_eq!(guards, (false, true));

                let star = ActionKind::Star;
                let star = crate::apply_thread_action(conn, thread, None, star, None)?.ids();
                let params = ActionParams {
                    target_folder_id: Some(PROJECTS),
                    ..Default::default()
                };
                let on = ActionKind::Move;
                let on = crate::apply_thread_action(conn, thread, None, on, Some(&params))?.ids();
                let ready = |now| -> Result<Vec<i64>> {
                    let due = repo::actions::due_except_send(conn, 1, now, 10)?;
                    let due = due
                        .into_iter()
                        .filter(|due| due.message_id == Some(message));
                    Ok(due.map(|due| due.id).collect())
                };
                let after = [star, on].concat();
                assert_eq!(after.len(), 2, "{kind}");
                // A JMAP server is told of each change by what it adds and
                // takes away, so there one can overtake another.
                let early = if kind == "jmap" {
                    after.clone()
                } else {
                    vec![]
                };
                assert_eq!(ready(due - 1)?, early, "{kind}");
                assert_eq!(ready(due)?, [vec![archive], after].concat(), "{kind}");
                Ok(())
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn undo_too_late_leaves_the_conversation_archived() {
    let answer = Answer::begin().await;
    let sent = answer.send(answer.wish().await).await;
    answer.state(sent.action_id, "done").await;
    assert!(!answer.core.cancel_send(sent.action_id).await.unwrap());
    answer.core.wait_for_send(sent.action_id).await.unwrap();
    assert_eq!(answer.folder().await, ARCHIVE);
    assert_eq!(answer.changes().await, [change("archive", "pending")]);
}

#[tokio::test]
async fn without_time_to_undo_the_conversation_goes_once_the_message_is_out() {
    let answer = Answer::begin().await;
    answer.no_time_to_undo().await;
    let sent = answer.send(answer.wish().await).await;
    answer.core.settle_answered_archives().await;
    assert_eq!(answer.folder().await, INBOX);
    let archived = answer.core.archived_with(sent.action_id);
    assert_eq!(archived.await.unwrap(), None);

    answer.state(sent.action_id, "done").await;
    answer.core.wait_for_send(sent.action_id).await.unwrap();
    assert_eq!(answer.folder().await, ARCHIVE);
    let archived = answer.core.archived_with(sent.action_id);
    let archived = archived.await.unwrap().unwrap();
    assert_eq!(archived.len(), 1);

    // Moved back by hand, it stays there.
    answer.core.undo_actions(archived).await.unwrap();
    answer.core.settle_answered_archives().await;
    assert_eq!(answer.folder().await, INBOX);
}

#[tokio::test]
async fn a_message_that_cannot_be_sent_brings_its_conversation_back() {
    // Nobody waits for the send here, so the app has to see to it by itself.
    let answer = Answer::begin().await;
    let sent = answer.send(answer.wish().await).await;
    assert_eq!(answer.folder().await, ARCHIVE);
    answer.state(sent.action_id, "failed").await;
    answer.core.bus.emit(CoreEvent::ActionState {
        action_id: sent.action_id,
        state: "failed".into(),
        error: Some("refused".into()),
    });
    answer.moves_to(INBOX).await;
}

/// A JMAP server took the message, and only its filing in Sent failed.
#[tokio::test]
async fn a_message_the_server_took_archives_though_its_filing_failed() {
    for at_once in [true, false] {
        let answer = Answer::begin_at("jmap").await;
        if !at_once {
            answer.no_time_to_undo().await;
        }
        let send = answer.send(answer.wish().await).await.action_id;
        answer
            .write(move |conn| {
                conn.execute(
                    "UPDATE pending_actions SET state = 'failed',
                            payload = json_set(payload, '$.jmapSubmissionAccepted', json('true'))
                     WHERE id = ?1",
                    [send],
                )?;
                Ok(())
            })
            .await;
        answer.core.settle_answered_archives().await;
        assert_eq!(answer.folder().await, ARCHIVE, "{at_once}");
        assert!(answer.write(unfinished).await.is_empty(), "{at_once}");
    }
}

/// The message is out, though the server refused some of the people it goes
/// to. A notice of its own names them.
#[tokio::test]
async fn a_message_refused_for_some_archives_its_conversation() {
    let answer = Answer::begin().await;
    answer.no_time_to_undo().await;
    let send = answer.send(answer.wish().await).await.action_id;
    let draft = answer.draft;
    answer
        .write(move |conn| {
            let refused = crate::models::RefusedRecipient {
                email: "b@test.dev".into(),
                reason: "550 no such user".into(),
            };
            repo::refused_recipients::note(conn, draft, &[refused])
        })
        .await;
    answer.state(send, "done").await;
    answer.core.wait_for_send(send).await.unwrap();
    assert_eq!(answer.folder().await, ARCHIVE);
}

#[tokio::test]
async fn a_message_that_fails_without_time_to_undo_archives_nothing() {
    let answer = Answer::begin().await;
    answer.no_time_to_undo().await;
    let sent = answer.send(answer.wish().await).await;
    answer.state(sent.action_id, "failed").await;
    assert!(answer.core.wait_for_send(sent.action_id).await.is_err());
    assert_eq!(answer.folder().await, INBOX);
    assert!(answer.changes().await.is_empty());
}

#[tokio::test]
async fn deleting_the_message_that_waits_brings_the_conversation_back() {
    let answer = Answer::begin().await;
    answer.send(answer.wish().await).await;
    answer.core.delete_draft(answer.draft).await.unwrap();
    answer.moves_to(INBOX).await;
}

#[tokio::test]
async fn a_conversation_moved_since_stays_where_it_is() {
    let answer = Answer::begin().await;
    let sent = answer.send(answer.wish().await).await;
    let thread = answer.thread;
    answer
        .core
        .db
        .write(move |conn| {
            let params = ActionParams {
                target_folder_id: Some(PROJECTS),
                ..Default::default()
            };
            crate::apply_thread_action(conn, thread, None, ActionKind::Move, Some(&params))?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(answer.core.cancel_send(sent.action_id).await.unwrap());
    assert_eq!(answer.folder().await, PROJECTS);
}

#[tokio::test]
async fn mail_from_somebody_else_meanwhile_keeps_the_conversation() {
    for at_once in [true, false] {
        let answer = Answer::begin().await;
        if !at_once {
            answer.no_time_to_undo().await;
        }
        let wish = answer.wish().await;
        let thread = answer.thread;
        let new = answer
            .write(move |conn| Ok(add_message(conn, thread, "b@test.dev", INBOX)))
            .await;
        let sent = answer.send(wish).await;
        answer.state(sent.action_id, "done").await;
        answer.core.wait_for_send(sent.action_id).await.unwrap();
        assert_eq!(answer.folder().await, INBOX, "{at_once}");
        assert_eq!(answer.folder_of(new).await, INBOX, "{at_once}");
        let archived = answer.core.archived_with(sent.action_id);
        assert_eq!(archived.await.unwrap(), None, "{at_once}");
    }
}

/// With no time to undo, mail can also come in while the message goes out.
#[tokio::test]
async fn mail_that_comes_while_the_answer_goes_out_keeps_the_conversation() {
    let answer = Answer::begin().await;
    answer.no_time_to_undo().await;
    let sent = answer.send(answer.wish().await).await;
    let thread = answer.thread;
    answer
        .write(move |conn| Ok(add_message(conn, thread, "b@test.dev", INBOX)))
        .await;
    answer.state(sent.action_id, "done").await;
    answer.core.wait_for_send(sent.action_id).await.unwrap();
    assert_eq!(answer.folder().await, INBOX);
}

#[tokio::test]
async fn the_persons_own_mail_and_mail_thrown_away_keep_nothing() {
    let answer = Answer::begin().await;
    let wish = answer.wish().await;
    let thread = answer.thread;
    answer
        .write(move |conn| {
            add_message(conn, thread, "me@test.dev", 3);
            add_message(conn, thread, "b@test.dev", TRASH);
            Ok(())
        })
        .await;
    answer.send(wish).await;
    assert_eq!(answer.folder().await, ARCHIVE);
}

#[tokio::test]
async fn a_list_of_single_messages_archives_the_answered_one_alone() {
    let answer = Answer::begin().await;
    let thread = answer.thread;
    let other = answer
        .write(move |conn| Ok(add_message(conn, thread, "b@test.dev", INBOX)))
        .await;
    let wish = answer
        .core
        .archive_answered(thread, Some(answer.message), true, ArchiveFrom::Inbox)
        .await
        .unwrap()
        .unwrap();
    let later = answer
        .write(move |conn| Ok(add_message(conn, thread, "c@test.dev", INBOX)))
        .await;
    let sent = answer.send(wish).await;
    assert_eq!(answer.folder().await, ARCHIVE);
    assert_eq!(answer.folder_of(other).await, INBOX);
    assert_eq!(answer.folder_of(later).await, INBOX);
    assert!(answer.core.cancel_send(sent.action_id).await.unwrap());
    assert_eq!(answer.folder().await, INBOX);
}

/// Archive takes the mail of the list the answer was begun in, and leaves the
/// rest of the conversation where it is.
#[tokio::test]
async fn a_conversation_in_several_folders_goes_as_with_archive() {
    for (from, folders) in [
        (ArchiveFrom::Inbox, [ARCHIVE, PROJECTS]),
        (ArchiveFrom::Folder(PROJECTS), [INBOX, ARCHIVE]),
        (ArchiveFrom::Wherever, [ARCHIVE, PROJECTS]),
    ] {
        let answer = Answer::begin().await;
        let thread = answer.thread;
        let filed = answer
            .write(move |conn| Ok(add_message(conn, thread, "b@test.dev", PROJECTS)))
            .await;
        let wish = answer
            .core
            .archive_answered(thread, None, false, from)
            .await
            .unwrap()
            .unwrap();
        answer.send(wish).await;
        assert_eq!(
            [answer.folder().await, answer.folder_of(filed).await],
            folders,
            "{from:?}"
        );
    }
}

/// The same conversation in two accounts is two, and the answer archives the
/// one it was begun in, whichever account it goes out from.
#[tokio::test]
async fn the_same_conversation_in_another_account_stays() {
    let answer = Answer::begin().await;
    let draft = answer.draft;
    let other = answer
        .write(move |conn| {
            conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                                       incoming_port, smtp_host, smtp_port, created_at,
                                       mail_protocol, settings_json)
                   SELECT 2, 'other@test.dev', provider, auth_kind, 'other', incoming_host,
                          incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                          settings_json
                   FROM accounts WHERE id = 1;
                 INSERT INTO folders (id, account_id, path, role)
                   VALUES (21, 2, 'INBOX', 'inbox'), (22, 2, 'Archive', 'archive'),
                          (24, 2, 'Drafts', 'drafts');",
            )?;
            let account = repo::accounts::get_config(conn, 2)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &account)?;
            let (thread, message) = testutil::seed_message(conn, "a@test.dev", "Plan", false);
            conn.execute("UPDATE threads SET account_id = 2 WHERE id = ?1", [thread])?;
            conn.execute(
                "UPDATE messages SET account_id = 2, folder_id = 21 WHERE id = ?1",
                [message],
            )?;
            // The reply goes out from the other account.
            conn.execute(
                "UPDATE messages SET account_id = 2, folder_id = 24, thread_id = ?2,
                        from_addr = 'other@test.dev' WHERE id = ?1",
                [draft, thread],
            )?;
            Ok(message)
        })
        .await;
    let sent = answer.send(answer.wish().await).await;
    assert_eq!(answer.folder().await, ARCHIVE);
    assert_eq!(answer.folder_of(other).await, 21);
    assert!(answer.core.cancel_send(sent.action_id).await.unwrap());
    assert_eq!(answer.folder().await, INBOX);
}

#[tokio::test]
async fn the_answer_goes_out_where_nothing_can_be_archived() {
    let answer = Answer::begin().await;
    let wish = answer.wish().await;
    answer
        .write(|conn| {
            conn.execute("DELETE FROM folders WHERE id = ?1", [ARCHIVE])?;
            Ok(())
        })
        .await;
    let sent = answer.send(wish).await;
    assert_eq!(answer.folder().await, INBOX);
    let archived = answer.core.archived_with(sent.action_id);
    assert_eq!(archived.await.unwrap(), None);
}

impl Answer {
    /// Why the conversation stays though it was to go with the send `send`.
    async fn stays_for(&self, send: i64) -> Option<NotArchived> {
        self.core.not_archived_with(send).await.unwrap()
    }
}

/// The reason is kept with the send, so it is there once the message is out,
/// also after a restart.
#[tokio::test]
async fn a_send_keeps_why_its_conversation_stays() {
    for at_once in [true, false] {
        let answer = Answer::begin().await;
        if !at_once {
            answer.no_time_to_undo().await;
        }
        let wish = answer.wish().await;
        answer
            .write(|conn| Ok(conn.execute("DELETE FROM folders WHERE id = ?1", [ARCHIVE])?))
            .await;
        let sent = answer.send(wish).await.action_id;
        let no_archive = Some(NotArchived::NoArchive("me@test.dev".into()));
        let before = no_archive.clone().filter(|_| at_once);
        assert_eq!(answer.stays_for(sent).await, before, "{at_once}");
        let answer = answer.restart().await;
        answer.state(sent, "done").await;
        answer.core.settle_answered_archives().await;
        answer.all_end().await;
        assert_eq!(answer.stays_for(sent).await, no_archive, "{at_once}");
        assert_eq!(answer.folder().await, INBOX);
    }
}

/// A mailbox somebody shares without its Archive keeps its mail.
#[tokio::test]
async fn a_shared_mailbox_that_keeps_its_mail_is_a_reason() {
    let answer = Answer::begin_at("jmap").await;
    let wish = answer.wish().await;
    answer
        .write(|conn| {
            conn.execute("DELETE FROM folders WHERE id = ?1", [ARCHIVE])?;
            conn.execute(
                "UPDATE accounts SET settings_json = json_set(settings_json,
                    '$.connection.oauthLoginEmail', 'somebody@test.dev')",
                [],
            )?;
            Ok(())
        })
        .await;
    let sent = answer.send(wish).await.action_id;
    assert_eq!(answer.folder().await, INBOX);
    let why = answer.stays_for(sent).await;
    assert_eq!(why, Some(NotArchived::NotAllowed));
}

/// Nothing is told of a conversation that went, or that new mail keeps.
#[tokio::test]
async fn a_conversation_that_went_or_has_new_mail_gives_no_reason() {
    for new_mail in [false, true] {
        let answer = Answer::begin().await;
        let (wish, thread) = (answer.wish().await, answer.thread);
        if new_mail {
            answer
                .write(move |conn| Ok(add_message(conn, thread, "b@test.dev", INBOX)))
                .await;
        }
        let sent = answer.send(wish).await.action_id;
        let folder = if new_mail { INBOX } else { ARCHIVE };
        assert_eq!(answer.folder().await, folder);
        assert_eq!(answer.stays_for(sent).await, None, "{new_mail}");
    }
}

#[tokio::test]
async fn only_a_message_of_the_conversation_is_answered_there() {
    let answer = Answer::begin().await;
    let (_, stranger) = answer
        .write(|conn| Ok(testutil::seed_message(conn, "b@test.dev", "Other", false)))
        .await;
    for (message, found) in [
        (Some(answer.message), Some(answer.message)),
        (None, Some(answer.message)),
        (Some(stranger), None),
        (Some(answer.draft), None),
    ] {
        let wish = answer
            .core
            .archive_answered(answer.thread, message, false, ArchiveFrom::Inbox)
            .await
            .unwrap();
        assert_eq!(wish.map(|wish| wish.message_id), found, "{message:?}");
    }
}

/// Why a conversation is in the Inbox or out of it, though none of its mail is
/// there: Archive ends that and moves nothing.
#[derive(Debug, Clone, Copy)]
enum Waits {
    /// It is snoozed.
    Snoozed,
    /// It is back, as nobody replied.
    Unanswered,
}

impl Answer {
    async fn begin_waiting(waits: Waits) -> Self {
        let answer = Self::begin().await;
        let (thread, message) = (answer.thread, answer.message);
        answer
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
                    [message, PROJECTS],
                )?;
                match waits {
                    Waits::Snoozed => {
                        repo::snoozes::set(conn, thread, 1, now_ms() + 3_600_000, None)?;
                    }
                    Waits::Unanswered => {
                        conn.execute(
                            "INSERT INTO reply_reminders
                               (sync_id, account_id, message_id, remind_at, due_at, thread_id)
                             VALUES (lower(hex(randomblob(16))), 1, 'sent-before', 1, 1, ?1)",
                            [thread],
                        )?;
                    }
                }
                Ok(())
            })
            .await;
        answer
    }

    /// Whether the conversation still waits.
    async fn waits(&self) -> bool {
        self.write(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS (SELECT 1 FROM snoozes)
                     OR EXISTS (SELECT 1 FROM reply_reminders WHERE due_at IS NOT NULL)",
                [],
                |row| row.get(0),
            )?)
        })
        .await
    }
}

#[tokio::test]
async fn a_conversation_that_waits_goes_once_the_message_is_out() {
    for waits in [Waits::Snoozed, Waits::Unanswered] {
        let answer = Answer::begin_waiting(waits).await;
        let send = answer.send(answer.wish().await).await.action_id;
        answer.core.settle_answered_archives().await;
        assert!(answer.waits().await, "{waits:?}");
        assert_eq!(answer.core.archived_with(send).await.unwrap(), None);

        answer.state(send, "done").await;
        answer.core.wait_for_send(send).await.unwrap();
        assert!(!answer.waits().await, "{waits:?}");
        let archived = answer.core.archived_with(send).await.unwrap();
        assert_eq!(archived, Some(Vec::new()), "{waits:?}");
    }
}

#[tokio::test]
async fn a_conversation_that_waits_stays_when_the_message_is_refused() {
    for waits in [Waits::Snoozed, Waits::Unanswered] {
        let answer = Answer::begin_waiting(waits).await;
        let send = answer.send(answer.wish().await).await.action_id;
        answer.state(send, "failed").await;
        assert!(answer.core.wait_for_send(send).await.is_err());
        assert!(answer.waits().await, "{waits:?}");
    }
}

#[tokio::test]
async fn a_conversation_that_waits_stays_when_the_message_is_taken_back() {
    for waits in [Waits::Snoozed, Waits::Unanswered] {
        let answer = Answer::begin_waiting(waits).await;
        let send = answer.send(answer.wish().await).await.action_id;
        assert!(answer.core.cancel_send(send).await.unwrap());
        assert!(answer.waits().await, "{waits:?}");
    }
}

/// Gmail archives a conversation as a whole when its older mail isn't here, and
/// so would take along what comes in while the message waits.
#[tokio::test]
async fn a_gmail_conversation_partly_here_goes_once_the_message_is_out() {
    for new_mail in [false, true] {
        let answer = Answer::begin_at("gmail").await;
        answer
            .write(|conn| Ok(conn.execute("UPDATE messages SET gm_msgid = gm_msgid + 1", [])?))
            .await;
        let send = answer.send(answer.wish().await).await.action_id;
        answer.core.settle_answered_archives().await;
        assert_eq!(answer.folder().await, INBOX, "{new_mail}");
        if new_mail {
            let thread = answer.thread;
            answer
                .write(move |conn| Ok(add_message(conn, thread, "b@test.dev", INBOX)))
                .await;
        }

        answer.state(send, "done").await;
        answer.core.wait_for_send(send).await.unwrap();
        let there = if new_mail { INBOX } else { ARCHIVE };
        assert_eq!(answer.folder().await, there, "{new_mail}");
    }
}

/// One message of it is archived by its own id.
#[tokio::test]
async fn a_single_message_of_a_gmail_conversation_partly_here_goes_at_once() {
    let answer = Answer::begin_at("gmail").await;
    answer
        .write(|conn| Ok(conn.execute("UPDATE messages SET gm_msgid = gm_msgid + 1", [])?))
        .await;
    let wish = answer
        .core
        .archive_answered(
            answer.thread,
            Some(answer.message),
            true,
            ArchiveFrom::Inbox,
        )
        .await
        .unwrap()
        .unwrap();
    answer.send(wish).await;
    assert_eq!(answer.folder().await, ARCHIVE);
}

#[tokio::test]
async fn a_message_for_later_archives_nothing() {
    let answer = Answer::begin().await;
    let mut later = args(answer.draft);
    later.send_at = Some(now_ms() + 3_600_000);
    let sent = answer
        .core
        .queue_send_and_archive(later, false, Some(answer.wish().await))
        .await
        .unwrap();
    assert_eq!(answer.folder().await, INBOX);
    answer.state(sent.action_id, "done").await;
    answer.core.wait_for_send(sent.action_id).await.unwrap();
    assert_eq!(answer.folder().await, INBOX);
}

/// Sent once more, for later or without the archive, the message no longer
/// takes the conversation with it.
#[tokio::test]
async fn queued_again_the_answer_brings_its_conversation_back() {
    for send_at in [None, Some(now_ms() + 3_600_000)] {
        let answer = Answer::begin().await;
        let first = answer.send(answer.wish().await).await;
        assert_eq!(answer.folder().await, ARCHIVE);
        let mut again = args(answer.draft);
        again.send_at = send_at;
        let second = answer.core.queue_send(again).await.unwrap();
        assert_eq!(second.action_id, first.action_id);
        assert_eq!(answer.folder().await, INBOX, "{send_at:?}");
    }
}

#[tokio::test]
async fn waiting_for_a_permission_the_conversation_is_back() {
    let answer = Answer::begin_at("graph").await;
    let sent = answer.send(answer.wish().await).await;
    let send = sent.action_id;
    let wait = move |conn: &Connection| {
        repo::actions::set_state(conn, send, "inflight", None)?;
        repo::graph_sends::wait(conn, send, SendPermission::Send)
    };
    answer.write(wait).await;
    answer.core.bus.emit(CoreEvent::SendPermissionsChanged);
    answer.moves_to(INBOX).await;

    // Allowed to go, it archives the conversation once it is out.
    answer
        .write(|conn| repo::graph_sends::release(conn, 1, SendPermission::Send))
        .await;
    answer.core.settle_answered_archives().await;
    assert_eq!(answer.folder().await, INBOX);
    answer.state(send, "done").await;
    answer.core.wait_for_send(send).await.unwrap();
    assert_eq!(answer.folder().await, ARCHIVE);
}

#[tokio::test]
async fn a_message_taken_back_while_it_waits_for_a_permission_archives_nothing() {
    let answer = Answer::begin_at("graph").await;
    let send = answer.send(answer.wish().await).await.action_id;
    answer
        .write(move |conn| {
            repo::actions::set_state(conn, send, "inflight", None)?;
            repo::graph_sends::wait(conn, send, SendPermission::Send)
        })
        .await;
    assert!(answer.core.cancel_send(send).await.unwrap());
    assert_eq!(answer.folder().await, INBOX);
    answer.core.settle_answered_archives().await;
    assert_eq!(answer.folder().await, INBOX);
    assert_eq!(answer.changes().await, [change("archive", "cancelled")]);
}

/// Only a message whose conversation is archived and that is still to go out
/// has the app look at the clock, and that once.
#[tokio::test]
async fn the_clock_counts_only_while_a_conversation_is_ahead_of_its_answer() {
    let answer = Answer::begin().await;
    let send = answer.send(answer.wish().await).await.action_id;
    let since = answer.core.answered_archives.since;
    let next = move |conn: &Connection, now: i64| -> Result<Option<i64>> {
        let found = look(conn, &BTreeSet::from([send]), now, since)?;
        assert!(found.open.contains(&send));
        Ok(found.next)
    };
    answer
        .write(move |conn| {
            let mut waiting = carried(conn, send)?.unwrap();
            let late = waiting.due + LATE_MS;
            assert_eq!(next(conn, waiting.due)?, Some(late));
            assert_eq!(next(conn, late - 1)?, Some(late));

            // Another message holds it up, and the end of that is an event.
            let (_, other) = testutil::seed_message(conn, "me@test.dev", "Long", false);
            let empty = serde_json::json!({});
            let first = repo::actions::enqueue(conn, 1, "send", Some(other), None, &empty, None)?;
            repo::actions::set_state(conn, first, "inflight", None)?;
            assert_eq!(next(conn, late + 1)?, None);
            repo::actions::set_state(conn, first, "done", None)?;

            // Its conversation is back, as it waits for the user.
            waiting.actions = None;
            write_carried(conn, send, &waiting)?;
            assert_eq!(next(conn, waiting.due)?, None);
            Ok(())
        })
        .await;
}

/// Without a network after a restart nobody waits for the message. Its
/// conversation comes back, and goes again once the message is out.
#[tokio::test]
async fn a_message_that_stays_behind_gives_its_conversation_back() {
    let answer = Answer::begin().await;
    let send = answer.send(answer.wish().await).await.action_id;
    let now = now_ms();
    let look = move |conn: &Connection, now: i64, since: i64| {
        let carried = carried(conn, send)?.unwrap();
        step(conn, send, &carried, now, since)
    };
    answer
        .write(move |conn| {
            let due = carried(conn, send)?.unwrap().due;
            assert_eq!(look(conn, due, 0)?, Step::Wait);
            assert_eq!(look(conn, due + LATE_MS, 0)?, Step::TakeBackForNow);
            // The app wasn't running when it was due.
            assert_eq!(look(conn, due + LATE_MS, due + 1)?, Step::Wait);
            // Another message holds it up.
            let (_, other) = testutil::seed_message(conn, "me@test.dev", "Long", false);
            let empty = serde_json::json!({});
            let first = repo::actions::enqueue(conn, 1, "send", Some(other), None, &empty, None)?;
            repo::actions::set_state(conn, first, "inflight", None)?;
            assert_eq!(look(conn, due + LATE_MS, 0)?, Step::Wait);
            repo::actions::set_state(conn, first, "done", None)?;
            conn.execute(
                "UPDATE pending_actions SET payload = json_set(payload, '$.archive.due', ?2)
                 WHERE id = ?1",
                [send, now - 3 * LATE_MS],
            )?;
            Ok(())
        })
        .await;
    let since = answer.core.answered_archives.since;
    let late = answer
        .core
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let carried = carried(&tx, send)?.unwrap();
            let step = step(&tx, send, &carried, since + LATE_MS, since)?;
            let threads = end(&tx, send, carried, step)?;
            tx.commit()?;
            Ok(threads)
        })
        .await
        .unwrap();
    assert_eq!(late, [answer.thread]);
    assert_eq!(answer.folder().await, INBOX);
    answer.state(send, "done").await;
    answer.core.settle_answered_archives().await;
    assert_eq!(answer.folder().await, ARCHIVE);
}

#[tokio::test]
async fn an_app_closed_in_between_sees_to_the_conversation_when_it_starts() {
    // The end of the send, whether there was time to undo, and where the
    // conversation belongs.
    for (state, undo, folder) in [
        ("done", true, ARCHIVE),
        ("done", false, ARCHIVE),
        ("failed", true, INBOX),
        ("failed", false, INBOX),
    ] {
        let answer = Answer::begin().await;
        if !undo {
            answer.no_time_to_undo().await;
        }
        let send = answer.send(answer.wish().await).await.action_id;
        // The app ends right after the send did, before anything else.
        answer.core.answered_archives.open.lock().await.clear();
        answer.state(send, state).await;
        let answer = answer.restart().await;
        answer.moves_to(folder).await;
        answer.all_end().await;
        assert_eq!(answer.folder().await, folder, "{state} {undo}");
    }
}

#[tokio::test]
async fn an_app_closed_before_the_answer_went_out_follows_it_after_the_start() {
    let answer = Answer::begin().await;
    let send = answer.send(answer.wish().await).await.action_id;
    let answer = answer.restart().await;
    assert_eq!(answer.folder().await, ARCHIVE);
    assert!(answer.core.cancel_send(send).await.unwrap());
    answer.moves_to(INBOX).await;
}

/// The app starts with a send it can't read, and sees to the others.
#[tokio::test]
async fn a_send_that_cannot_be_read_holds_up_no_other() {
    let answer = Answer::begin().await;
    let send = answer.send(answer.wish().await).await.action_id;
    answer.core.answered_archives.open.lock().await.clear();
    answer.state(send, "failed").await;
    let broken = answer
        .write(|conn| {
            let (_, other) = testutil::seed_message(conn, "me@test.dev", "Other", false);
            let empty = serde_json::json!({});
            let broken = repo::actions::enqueue(conn, 1, "send", Some(other), None, &empty, None)?;
            repo::actions::set_state(conn, broken, "failed", None)?;
            conn.execute(
                "UPDATE pending_actions SET payload = '{' WHERE id = ?1",
                [broken],
            )?;
            Ok(broken)
        })
        .await;
    let answer = answer.restart().await;
    answer.moves_to(INBOX).await;
    let found = answer.core.archived_with(broken).await.unwrap();
    assert_eq!(found, None);
    answer
        .write(move |conn| {
            let payload = serde_json::json!({ "draftId": 1 });
            repo::actions::set_payload(conn, broken, &payload)
        })
        .await;
}

/// A send of an earlier version says nothing of an archive, and one of a later
/// version may say it in another way. Both go out as they are.
#[tokio::test]
async fn a_send_that_says_nothing_of_an_archive_is_left_alone() {
    let answer = Answer::begin().await;
    let sent = answer.core.queue_send(args(answer.draft)).await.unwrap();
    let send = sent.action_id;
    let payload = move |conn: &Connection| {
        let payload: String = conn.query_row(
            "SELECT payload FROM pending_actions WHERE id = ?1",
            [send],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str::<serde_json::Value>(&payload)?)
    };
    let before = answer.write(payload).await;
    assert!(before.get("archive").is_none());
    let answer = answer.restart().await;
    answer.core.settle_answered_archives().await;
    assert_eq!(answer.write(payload).await, before);
    answer
        .write(move |conn| {
            conn.execute(
                "UPDATE pending_actions
                 SET payload = json_set(payload, '$.archive', json('{\"ended\":false}'))
                 WHERE id = ?1",
                [send],
            )?;
            Ok(())
        })
        .await;
    let answer = answer.restart().await;
    answer.state(send, "done").await;
    answer.core.wait_for_send(send).await.unwrap();
    assert_eq!(answer.folder().await, INBOX);
}

/// An earlier version sends the message as it stands and leaves the note.
#[test]
fn the_rest_of_the_payload_reads_as_before() {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    let (_, draft) = testutil::seed_message(&conn, "me@test.dev", "Plan", false);
    let payload = serde_json::json!({ "draftId": draft });
    let send = repo::actions::enqueue(&conn, 1, "send", Some(draft), None, &payload, None).unwrap();
    let carried_now = |actions: Option<Vec<i64>>| Carried {
        archive: ArchiveAnswered {
            message_id: 1,
            newest: 1,
            alone: false,
            from: ArchiveFrom::Folder(5),
        },
        due: 9,
        actions,
        stays: false,
        why: None,
        ended: false,
    };
    write_carried(&conn, send, &carried_now(None)).unwrap();
    let mut old = repo::actions::get(&conn, send).unwrap().unwrap().payload;
    assert_eq!(old["draftId"], draft);

    // The queue writes the payload it read before the archive was made.
    write_carried(&conn, send, &carried_now(Some(vec![4]))).unwrap();
    old["sentAppendStarted"] = true.into();
    repo::actions::set_payload(&conn, send, &old).unwrap();
    let kept = repo::actions::get(&conn, send).unwrap().unwrap().payload;
    assert_eq!(kept["sentAppendStarted"], true);
    assert_eq!(kept["archive"]["actions"], serde_json::json!([4]));
    assert_eq!(kept["archive"]["from"], serde_json::json!({ "folder": 5 }));
}
