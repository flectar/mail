//! Many changes at once on an IMAP server.

use super::super::stand_in::{Mailboxes, Server, Stored, Ways, stored};
use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::models::{ActionKind, ActionParams, ActionTarget, PerformActionArgs};
use crate::{Core, config::Paths, db::testutil};
use rusqlite::params;
use std::sync::Arc;
use tokio::sync::Semaphore;

const INBOX: i64 = 1;
const ARCHIVE: i64 = 2;
const TRASH: i64 = 3;
const PROJECTS: i64 = 4;
const JUNK: i64 = 5;

/// The Message-ID of the message that had `uid` in the Inbox at first.
fn name(uid: u32) -> String {
    format!("{uid}@test.dev")
}

/// An account whose Inbox has the same mail here and on the server.
struct World {
    _temp: tempfile::TempDir,
    core: Core,
    /// One for all turns, as the account's worker has.
    ctx: SyncCtx,
    config: AccountConfig,
    server: Server,
    session: Session,
    /// The messages here, by the UIDs they had in the Inbox at first.
    mail: BTreeMap<u32, i64>,
}

impl World {
    async fn new(uids: impl IntoIterator<Item = u32>, ways: Ways) -> Self {
        let uids = uids.into_iter().collect::<Vec<_>>();
        let inbox = uids.iter().map(|uid| stored(*uid, &name(*uid), &[]));
        let next = uids.iter().max().unwrap() + 1;
        let mailboxes = Mailboxes::from([
            ("INBOX".into(), (next, inbox.collect())),
            ("Archive".into(), (100, Vec::new())),
            ("Trash".into(), (200, Vec::new())),
            ("Projects".into(), (300, Vec::new())),
        ]);
        let temp = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            temp.path().join("credentials.json"),
        ));
        let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
            .await
            .unwrap();
        let seeded = core.db.write(move |conn| {
            let tx = conn.transaction()?;
            testutil::seed_account(&tx);
            tx.execute_batch(
                "UPDATE folders SET uidvalidity = 7;
                 INSERT INTO folders (id, account_id, path, role, uidvalidity)
                   VALUES (2, 1, 'Archive', 'archive', 7), (3, 1, 'Trash', 'trash', 7),
                          (4, 1, 'Projects', NULL, 7);",
            )?;
            let mut mail = BTreeMap::new();
            for uid in uids {
                tx.execute(
                    "INSERT INTO threads (account_id, subject_norm, unread_count, last_message_at)
                     VALUES (1, 'plans', 1, 1000)",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id,
                       subject, from_addr, date, is_read, is_draft, is_outgoing)
                     VALUES (?1, 1, 1, ?2, ?3, 'Plans', 'alice@test.dev', 1000, 0, 0, 0)",
                    params![tx.last_insert_rowid(), uid, name(uid)],
                )?;
                mail.insert(uid, tx.last_insert_rowid());
            }
            tx.commit()?;
            Ok((repo::accounts::get_config(conn, 1)?.unwrap(), mail))
        });
        let (config, mail) = seeded.await.unwrap();
        let server = Server::with(mailboxes, ways).await;
        let session = server.connect().await;
        Self {
            _temp: temp,
            ctx: core.sync_ctx(),
            core,
            config,
            server,
            session,
            mail,
        }
    }

    /// Does `kind` to the messages that had `uids` in the Inbox at first.
    async fn perform(&self, kind: ActionKind, uids: impl IntoIterator<Item = u32>) -> Vec<i64> {
        self.perform_with(kind, uids, ActionParams::default()).await
    }

    async fn perform_with(
        &self,
        kind: ActionKind,
        uids: impl IntoIterator<Item = u32>,
        params: ActionParams,
    ) -> Vec<i64> {
        let mail = uids.into_iter().map(|uid| self.mail[&uid]).collect();
        let args = PerformActionArgs {
            kind,
            target: ActionTarget::Messages(mail),
            params: Some(params),
        };
        self.core.perform_action(args).await.unwrap().action_ids
    }

    /// An account whose Junk has all its mail, for a long time.
    async fn with_junk(uids: impl IntoIterator<Item = u32>) -> Self {
        let ways = Ways {
            tells_uids: true,
            ..Default::default()
        };
        let mut world = Self::new(uids, ways).await;
        world.server.change(|mailboxes| {
            mailboxes.insert("Junk".into(), (400, Vec::new()));
        });
        let junk = world.core.db.write(|conn| {
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role, uidvalidity)
                 VALUES (?1, 1, 'Junk', 'spam', 7)",
                [JUNK],
            )?;
            Ok(())
        });
        junk.await.unwrap();
        let all = world.mail.keys().copied().collect::<Vec<_>>();
        world.perform(ActionKind::Spam, all.clone()).await;
        world.run().await;
        assert_eq!(world.mail_in("Junk"), all);
        let long_ago = world.core.db.write(|conn| {
            conn.execute("UPDATE messages SET folder_since = 1", [])?;
            Ok(())
        });
        long_ago.await.unwrap();
        world.server.commands();
        world
    }

    async fn turn(&mut self) -> Result<ActionSliceResult> {
        execute(&self.ctx, &self.config, &mut self.session).await
    }

    /// Takes turns until nothing is due.
    async fn run(&mut self) {
        while self.turn().await.unwrap().due_remaining {}
    }

    /// Makes due what waits for its next try.
    async fn try_again(&self) {
        let due = self.core.db.write(|conn| {
            conn.execute("UPDATE pending_actions SET not_before = NULL", [])?;
            Ok(())
        });
        due.await.unwrap();
    }

    /// How many actions of each kind are in each state.
    async fn outcomes(&self) -> Vec<(String, String, i64)> {
        let outcomes = self.core.db.read(|conn| {
            let mut statement = conn.prepare(
                "SELECT kind, state, count(*) FROM pending_actions GROUP BY 1, 2 ORDER BY 1, 2",
            )?;
            let rows =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        outcomes.await.unwrap()
    }

    /// The folder and UID that each message has here.
    async fn here(&self) -> BTreeMap<u32, (i64, Option<i64>)> {
        let rows = self.core.db.read(|conn| {
            let mut statement = conn.prepare("SELECT message_id, folder_id, uid FROM messages")?;
            let rows = statement.query_map([], |row| {
                let name: String = row.get(0)?;
                let uid = name.split_once('@').unwrap().0.parse::<u32>().unwrap();
                Ok((uid, (row.get(1)?, row.get(2)?)))
            })?;
            Ok(rows.collect::<rusqlite::Result<BTreeMap<_, _>>>()?)
        });
        rows.await.unwrap()
    }

    /// The mail in a mailbox of the server: the UIDs it had in the Inbox at
    /// first.
    fn mail_in(&self, mailbox: &str) -> Vec<u32> {
        let mail = self.server.mailbox(mailbox).into_iter();
        mail.map(|message| {
            message
                .message_id
                .split_once('@')
                .unwrap()
                .0
                .parse()
                .unwrap()
        })
        .collect()
    }
}

fn outcome(kind: &str, state: &str, count: i64) -> (String, String, i64) {
    (kind.into(), state.into(), count)
}

/// A folder opens once, and then one command does the same to all its mail,
/// the flags before the moves. The mail has its new UIDs at once, so what comes
/// next, such as Undo, needs no search.
#[tokio::test]
async fn changes_go_out_by_folder_and_kind() {
    let ways = Ways {
        tells_uids: true,
        ..Default::default()
    };
    let mut world = World::new(1..=8, ways).await;
    let into = ActionParams {
        target_folder_id: Some(PROJECTS),
        ..Default::default()
    };
    world.perform_with(ActionKind::Move, 7..=8, into).await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        ["SELECT \"INBOX\"", "UID MOVE 7:8 \"Projects\""]
    );

    let label = world
        .core
        .db
        .write(|conn| Ok(repo::labels::save(conn, None, "Work", "#123456", 0, Some(1))?.id));
    let label = ActionParams {
        label_id: Some(label.await.unwrap()),
        ..Default::default()
    };
    world.perform(ActionKind::MarkRead, 1..=8).await;
    world.perform(ActionKind::Star, 2..=3).await;
    world
        .perform_with(ActionKind::AddLabel, [1, 5], label)
        .await;
    let archived = world.perform(ActionKind::Archive, 1..=4).await;
    world.perform(ActionKind::Trash, 5..=5).await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        [
            "SELECT \"INBOX\"",
            "UID STORE 2:3 +FLAGS.SILENT (\\Flagged)",
            "UID STORE 1:6 +FLAGS.SILENT (\\Seen)",
            "UID STORE 1,5 +FLAGS.SILENT (work)",
            "UID MOVE 1:4 \"Archive\"",
            "UID MOVE 5 \"Trash\"",
            "SELECT \"Projects\"",
            "UID STORE 300:301 +FLAGS.SILENT (\\Seen)",
        ]
    );
    assert_eq!(
        world.server.mailbox("Trash"),
        [stored(200, &name(5), &["\\Seen", "work"])]
    );
    let here = BTreeMap::from([
        (1, (ARCHIVE, Some(100))),
        (2, (ARCHIVE, Some(101))),
        (3, (ARCHIVE, Some(102))),
        (4, (ARCHIVE, Some(103))),
        (5, (TRASH, Some(200))),
        (6, (INBOX, Some(6))),
        (7, (PROJECTS, Some(300))),
        (8, (PROJECTS, Some(301))),
    ]);
    assert_eq!(world.here().await, here);

    assert!(world.core.undo_actions(archived).await.unwrap());
    world.run().await;
    assert_eq!(
        world.server.commands(),
        ["SELECT \"Archive\"", "UID MOVE 100:103 \"INBOX\""]
    );
    assert_eq!(world.mail_in("INBOX"), [6, 1, 2, 3, 4]);
    assert_eq!(world.here().await[&1], (INBOX, Some(9)));
}

#[tokio::test]
async fn the_last_change_to_a_flag_counts() {
    let mut world = World::new(1..=3, Ways::default()).await;
    world.perform(ActionKind::MarkRead, 1..=3).await;
    world.perform(ActionKind::Star, 1..=3).await;
    world.perform(ActionKind::MarkUnread, 2..=2).await;
    world.perform(ActionKind::Unstar, 1..=3).await;
    world.perform(ActionKind::Star, 3..=3).await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        [
            "SELECT \"INBOX\"",
            "UID STORE 1:2 -FLAGS.SILENT (\\Flagged)",
            "UID STORE 3 +FLAGS.SILENT (\\Flagged)",
            "UID STORE 2 -FLAGS.SILENT (\\Seen)",
            "UID STORE 1,3 +FLAGS.SILENT (\\Seen)",
        ]
    );
}

/// What a command does to a whole folder keeps its place among the changes
/// before and after it.
#[tokio::test]
async fn changes_wait_for_one_to_the_whole_folder() {
    let mut world = World::new(1..=3, Ways::default()).await;
    world.perform(ActionKind::MarkRead, 1..=1).await;
    world.run().await;
    world.perform(ActionKind::MarkUnread, 1..=1).await;
    let all_read = world.core.db.write(|conn| {
        conn.execute("UPDATE messages SET is_read = 1", [])?;
        let through = serde_json::json!({"folderId": INBOX, "throughUid": 3, "uidValidity": 7});
        repo::actions::enqueue(conn, 1, "mark_folder_read", None, None, &through, None)
    });
    all_read.await.unwrap();
    world.perform(ActionKind::MarkUnread, 2..=2).await;
    world.run().await;
    let read = world.server.mailbox("INBOX").into_iter();
    let read = read.map(|message| message.flags == ["\\Seen"]);
    assert_eq!(read.collect::<Vec<_>>(), [true, false, true]);
}

/// A server turns a command down over one of its messages. The others still
/// change, and that one goes back to where it was.
#[tokio::test]
async fn a_refused_message_holds_no_others_back() {
    for (capabilities, tells_uids) in [
        ("IMAP4rev1 MOVE UIDPLUS", true),
        ("IMAP4rev1 MOVE UIDPLUS", false),
        ("IMAP4rev1 UIDPLUS", true),
    ] {
        let ways = Ways {
            capabilities,
            tells_uids,
            refusing: [name(7)].into(),
            ..Default::default()
        };
        let mut world = World::new(1..=40, ways).await;
        world.perform(ActionKind::Star, 1..=40).await;
        world.perform(ActionKind::Archive, 1..=40).await;
        world.run().await;

        assert_eq!(world.server.mailbox("INBOX"), [stored(7, &name(7), &[])]);
        assert_eq!(world.mail_in("Archive").len(), 39);
        assert_eq!(
            world.outcomes().await,
            [
                outcome("archive", "done", 39),
                outcome("archive", "failed", 1),
                outcome("star", "done", 39),
                outcome("star", "failed", 1),
            ]
        );
        let mut here = world.here().await;
        assert_eq!(here.remove(&7), Some((INBOX, Some(7))));
        for (uid, (folder, new)) in here {
            assert_eq!(folder, ARCHIVE);
            // Also what moved with a command that the server refused.
            assert_eq!(new.is_some(), tells_uids, "{uid}");
        }
        // One by one it would take 80 and more.
        let commands = world.server.commands();
        assert!(commands.len() <= 50, "{commands:#?}");
    }
}

/// What a server says of a mailbox goes for all the mail, so it is asked once.
#[tokio::test]
async fn a_refused_mailbox_is_asked_once() {
    for (answer, commands) in [
        (
            ("UID MOVE", "NO [NOPERM] Read-only mailbox"),
            vec!["SELECT \"INBOX\"", "UID MOVE 1:5 \"Archive\""],
        ),
        (
            ("SELECT", "NO [NONEXISTENT] Unknown Mailbox"),
            vec!["SELECT \"INBOX\""],
        ),
    ] {
        let ways = Ways {
            answers: vec![answer],
            ..Default::default()
        };
        let mut world = World::new(1..=5, ways).await;
        world.perform(ActionKind::Archive, 1..=5).await;
        world.run().await;
        assert_eq!(world.server.commands(), commands);
        assert_eq!(world.outcomes().await, [outcome("archive", "failed", 5)]);
        for (uid, here) in world.here().await {
            assert_eq!(here, (INBOX, Some(i64::from(uid))));
        }
    }
}

/// A server that can't for now is asked again later, for all of it at once.
#[tokio::test]
async fn changes_wait_while_the_server_cannot() {
    let ways = Ways {
        answers: vec![("UID MOVE", "NO [UNAVAILABLE] Storage is down")],
        ..Default::default()
    };
    let mut world = World::new(1..=5, ways).await;
    world.perform(ActionKind::Archive, 1..=4).await;
    world.run().await;
    let waiting = world.core.db.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(*), count(DISTINCT not_before), min(attempts), max(attempts)
             FROM pending_actions WHERE state = 'pending' AND not_before > created_at",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?)
    });
    let waiting: (i64, i64, i64, i64) = waiting.await.unwrap();
    assert_eq!(waiting, (4, 1, 1, 1));
    assert_eq!(
        world.server.commands(),
        ["SELECT \"INBOX\"", "UID MOVE 1:4 \"Archive\""]
    );

    // Mail that hasn't failed goes apart from it.
    world.server.now(|ways| ways.answers.clear());
    world.try_again().await;
    world.perform(ActionKind::Archive, 5..=5).await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        [
            "SELECT \"INBOX\"",
            "UID MOVE 5 \"Archive\"",
            "UID MOVE 1:4 \"Archive\"",
        ]
    );
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 5)]);
}

/// The connection goes away before the server says how it went. The changes go
/// out again, in smaller parts should they have been too much for the server,
/// and mail that did move is passed over.
#[tokio::test]
async fn unanswered_changes_go_out_again_in_smaller_parts() {
    let ways = Ways {
        capabilities: "IMAP4rev1 MOVE UIDPLUS MESSAGELIMIT=8",
        tells_uids: true,
        gone_after: Some("UID MOVE"),
        ..Default::default()
    };
    let mut world = World::new(1..=8, ways).await;
    world.perform(ActionKind::Archive, 1..=8).await;
    assert!(world.turn().await.is_err());
    assert_eq!(world.outcomes().await, [outcome("archive", "pending", 8)]);
    // The server has the first two back where they were, as if it had stopped
    // before those.
    world.server.change(|mailboxes| {
        let archive = &mut mailboxes.get_mut("Archive").unwrap().1;
        let mut back = archive.drain(..2).collect::<Vec<_>>();
        for (message, uid) in back.iter_mut().zip(1..) {
            message.uid = uid;
        }
        mailboxes.get_mut("INBOX").unwrap().1 = back;
    });
    world.server.commands();

    world.session = world.server.connect().await;
    world.try_again().await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        [
            "SELECT \"INBOX\"",
            "UID MOVE 1:2 \"Archive\"",
            "UID MOVE 3:4 \"Archive\"",
            "UID MOVE 5:6 \"Archive\"",
            "UID MOVE 7:8 \"Archive\"",
        ]
    );
    assert_eq!(world.mail_in("Archive"), [3, 4, 5, 6, 7, 8, 1, 2]);
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 8)]);
    // The next sync of the folder finds those that the server didn't name.
    let here = world.here().await;
    assert_eq!(here[&2], (ARCHIVE, Some(109)));
    assert_eq!(here[&3], (ARCHIVE, None));
}

/// Mail that is gone from the folder on the server needs no change there, and
/// the rest has its new UIDs all the same.
#[tokio::test]
async fn mail_that_is_gone_is_passed_over() {
    let ways = Ways {
        tells_uids: true,
        ..Default::default()
    };
    let mut world = World::new(1..=5, ways).await;
    world.server.change(|mailboxes| {
        let inbox = &mut mailboxes.get_mut("INBOX").unwrap().1;
        inbox.retain(|message| message.uid != 3);
    });
    world.perform(ActionKind::Archive, 1..=5).await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        [
            "SELECT \"INBOX\"",
            "UID MOVE 1:5 \"Archive\"",
            "UID MOVE 3 \"Archive\"",
        ]
    );
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 5)]);
    let here = world.here().await;
    assert_eq!(here[&3], (ARCHIVE, None));
    assert_eq!(here[&4], (ARCHIVE, Some(102)));
}

/// A server that takes only so many messages at once says how many, or moves as
/// many and names them.
#[tokio::test]
async fn a_server_gets_no_more_than_it_takes() {
    for (capabilities, moves_at_once, moves) in [
        (
            "IMAP4rev1 MOVE UIDPLUS MESSAGELIMIT=3",
            usize::MAX,
            ["1:3", "4:6", "7"],
        ),
        ("IMAP4rev1 MOVE UIDPLUS", 3, ["1:7", "4:7", "7"]),
    ] {
        let ways = Ways {
            capabilities,
            moves_at_once,
            tells_uids: true,
            ..Default::default()
        };
        let mut world = World::new(1..=7, ways).await;
        world.perform(ActionKind::Archive, 1..=7).await;
        world.run().await;
        let moves = moves.map(|set| format!("UID MOVE {set} \"Archive\""));
        assert_eq!(world.server.commands()[1..], moves);
        assert_eq!(world.mail_in("Archive"), [1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(world.here().await[&7], (ARCHIVE, Some(106)));
    }
}

/// Mail from all over a folder takes more characters to name than a server
/// takes in one command.
#[tokio::test]
async fn commands_are_no_longer_than_the_server_takes() {
    for (capabilities, longest_command, moves) in [
        ("IMAP4rev1 MOVE UIDPLUS", 1_000, 3),
        ("IMAP4rev1 MOVE UIDPLUS CONDSTORE", 8_000, 1),
    ] {
        let ways = Ways {
            capabilities,
            longest_command,
            ..Default::default()
        };
        let mut world = World::new((1..=300).map(|n| n * 10_007), ways).await;
        let mail = world.mail.keys().copied().collect::<Vec<_>>();
        world.perform(ActionKind::Archive, mail.clone()).await;
        world.run().await;
        assert_eq!(world.server.commands().len(), 1 + moves);
        assert_eq!(world.mail_in("Archive"), mail);
        assert_eq!(world.outcomes().await, [outcome("archive", "done", 300)]);
    }
}

/// Undo while the server moves the mail takes it back from where it went.
#[tokio::test]
async fn undo_during_a_move_takes_the_mail_back() {
    let permits = Arc::new(Semaphore::new(0));
    let ways = Ways {
        tells_uids: true,
        answers_late: Some(("UID MOVE", permits.clone())),
        ..Default::default()
    };
    let mut world = World::new(1..=3, ways).await;
    let archived = world.perform(ActionKind::Archive, 1..=3).await;
    let ctx = world.core.sync_ctx();
    let World {
        core,
        config,
        server,
        session,
        ..
    } = &mut world;
    let moving = |command: &String| command.starts_with("UID MOVE");
    let (turn, ()) = tokio::join!(execute(&ctx, config, session), async {
        while !server.commands().iter().any(moving) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(core.undo_actions(archived).await.unwrap());
        permits.add_permits(2);
    });
    turn.unwrap();
    world.run().await;
    assert_eq!(world.mail_in("INBOX"), [1, 2, 3]);
    assert!(world.mail_in("Archive").is_empty());
    let commands = world.server.commands();
    assert_eq!(
        commands,
        ["SELECT \"Archive\"", "UID MOVE 100:102 \"INBOX\""]
    );
    assert_eq!(world.here().await[&3], (INBOX, Some(6)));
}

/// Deleting mail for good takes the mail that is asked for, and leaves what
/// another app only marked as deleted.
#[tokio::test]
async fn mail_in_trash_is_deleted_at_once() {
    let ways = Ways {
        tells_uids: true,
        ..Default::default()
    };
    let mut world = World::new(1..=4, ways).await;
    world.perform(ActionKind::Trash, 1..=4).await;
    world.run().await;
    let marked = stored(210, "marked@test.dev", &["\\Deleted"]);
    world.server.change(|mailboxes| {
        let trash = &mut mailboxes.get_mut("Trash").unwrap().1;
        trash.push(marked.clone());
    });
    world.server.commands();

    world.perform(ActionKind::DeletePermanently, 1..=4).await;
    world.run().await;
    assert_eq!(
        world.server.commands(),
        [
            "SELECT \"Trash\"",
            "UID STORE 200:203 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 200:203",
        ]
    );
    assert_eq!(world.server.mailbox("Trash"), [marked]);
    assert!(world.here().await.is_empty());
}

/// Junk that empties itself of old mail does so on the server too, but for
/// what somebody took out before the server heard of it.
#[tokio::test]
async fn old_mail_in_junk_is_deleted_on_the_server() {
    let mut world = World::with_junk(1..=4).await;
    world.core.set_folder_cleanup(0, 30).await.unwrap();
    world.perform(ActionKind::NotSpam, 3..=3).await;
    world.perform(ActionKind::Trash, 4..=4).await;
    world.run().await;
    let deleted = "UID EXPUNGE 400:401".to_owned();
    assert!(world.server.commands().contains(&deleted));
    assert!(world.mail_in("Junk").is_empty());
    assert_eq!(world.mail_in("INBOX"), [3]);
    assert_eq!(world.mail_in("Trash"), [4]);
    let here = world.here().await;
    let here = here.iter().map(|(uid, (folder, _))| (*uid, *folder));
    assert_eq!(here.collect::<Vec<_>>(), [(3, INBOX), (4, TRASH)]);
    let outcomes = world.outcomes().await;
    let deletions = outcome("delete_permanently", "done", 4);
    assert!(outcomes.contains(&deletions), "{outcomes:?}");
}

/// A server that can't delete single messages keeps old mail. It is asked
/// once, not at every cleanup, and the account can be named (#1836).
#[tokio::test]
async fn old_mail_a_server_cant_delete_is_asked_for_once() {
    let mut world = World::with_junk(1..=2).await;
    world
        .server
        .now(|ways| ways.capabilities = "IMAP4rev1 MOVE");
    assert!(world.core.keeps_old_mail().await.unwrap().is_empty());
    let mut events = world.core.bus.subscribe();
    world.core.set_folder_cleanup(0, 30).await.unwrap();
    world.run().await;
    assert_eq!(world.mail_in("Junk"), [1, 2]);
    let refused = outcome("delete_permanently", "failed", 2);
    assert!(world.outcomes().await.contains(&refused));
    // Its capabilities say so for all of them.
    assert_eq!(world.server.commands(), ["SELECT \"Junk\""]);

    assert_eq!(world.core.empty_old_mail().await.unwrap(), 0);
    assert!(world.outcomes().await.contains(&refused));
    assert_eq!(world.core.keeps_old_mail().await.unwrap(), [1]);
    let mut told = 0;
    while let Ok(event) = events.try_recv() {
        told += usize::from(matches!(event, CoreEvent::OldMailKept { account_id: 1 }));
    }
    assert_eq!(told, 1);
}

/// The refusals are forgotten after a week, and the server is asked again. It
/// may have learned to delete single messages.
#[tokio::test]
async fn a_server_that_kept_old_mail_is_asked_again_after_a_week() {
    let mut world = World::with_junk(1..=2).await;
    world
        .server
        .now(|ways| ways.capabilities = "IMAP4rev1 MOVE");
    world.core.set_folder_cleanup(0, 30).await.unwrap();
    world.run().await;
    let finished = async |days: i64| {
        let at = now_ms() - days * 24 * 60 * 60 * 1000;
        let set = world.core.db.write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET finished_at = ?1 WHERE state = 'failed'",
                [at],
            )?;
            Ok(())
        });
        set.await.unwrap();
        world.core.forget_finished_actions().await.unwrap();
    };
    finished(6).await;
    assert_eq!(world.core.keeps_old_mail().await.unwrap(), [1]);
    assert_eq!(world.core.empty_old_mail().await.unwrap(), 0);
    finished(8).await;
    assert!(world.core.keeps_old_mail().await.unwrap().is_empty());
    assert_eq!(world.core.empty_old_mail().await.unwrap(), 2);
}

/// The same for a message whose turn comes by itself.
#[tokio::test]
async fn a_message_in_junk_is_deleted_by_itself() {
    let mut world = World::with_junk(1..=2).await;
    world.perform(ActionKind::DeletePermanently, 1..=1).await;
    let ctx = world.core.sync_ctx();
    let due = ctx
        .db
        .read(|conn| repo::actions::due_except_send(conn, 1, now_ms(), 10));
    let due = due.await.unwrap();
    assert_eq!(due.len(), 1);
    let target = super::super::ActionTarget::Imap(&world.config, &mut world.session);
    let mut turn = batch::Turn::begin(&ctx, &world.config);
    turn.one_by_one(target, due).await.unwrap();
    assert_eq!(world.mail_in("Junk"), [2]);
    let here = world.here().await;
    assert_eq!(here.keys().copied().collect::<Vec<_>>(), [2]);
}

/// Mail that somebody takes out of Trash before the server hears of its
/// deletion is back where they put it, and nobody is told of a failure.
#[tokio::test]
async fn a_deletion_of_mail_taken_out_since_ends_quietly() {
    let ways = Ways {
        tells_uids: true,
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    world.perform(ActionKind::Trash, 1..=2).await;
    world.run().await;
    let mut events = world.core.bus.subscribe();
    world.perform(ActionKind::DeletePermanently, 1..=2).await;
    let to_inbox = ActionParams {
        target_folder_id: Some(INBOX),
        ..Default::default()
    };
    world.perform_with(ActionKind::Move, 2..=2, to_inbox).await;
    world.run().await;
    assert!(world.mail_in("Trash").is_empty());
    assert_eq!(world.mail_in("INBOX"), [2]);
    let here = world.here().await;
    let here = here.iter().map(|(uid, (folder, _))| (*uid, *folder));
    assert_eq!(here.collect::<Vec<_>>(), [(2, INBOX)]);
    let deletions = outcome("delete_permanently", "done", 2);
    assert!(world.outcomes().await.contains(&deletions));
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, crate::events::CoreEvent::ChangeFailed { .. }),
            "{event:?}"
        );
    }
}

/// Without UIDPLUS the server can't delete single messages. The user hears
/// so, and the message stays in Trash (#2158).
#[tokio::test]
async fn a_server_that_deletes_no_single_message_is_named_as_the_reason() {
    use crate::events::{ChangeFailure, CoreEvent};
    let ways = Ways {
        tells_uids: true,
        ..Default::default()
    };
    let mut world = World::new(1..=1, ways).await;
    world.perform(ActionKind::Trash, 1..=1).await;
    world.run().await;
    world.server.now(|ways| ways.capabilities = "IMAP4rev1");
    let mut events = world.core.bus.subscribe();
    let deletions = world.perform(ActionKind::DeletePermanently, [1]).await;
    world.run().await;
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::ChangeFailed { action_id, why } = event {
            told.push((action_id, why));
        }
    }
    assert_eq!(told, [(deletions[0], ChangeFailure::NotSingly)]);
    assert_eq!(world.mail_in("Trash"), [1]);
}

/// A deletion of a whole conversation can have waited since a version that
/// queued one for its mail in Junk too (#1793).
#[tokio::test]
async fn a_conversation_deleted_before_an_update_keeps_its_mail_in_junk() {
    let mut world = World::with_junk(1..=1).await;
    let message = world.mail[&1];
    let waiting = world.core.db.write(move |conn| {
        let payload = serde_json::json!({"folderId": JUNK, "uid": 400});
        let kind = "delete_permanently";
        repo::actions::enqueue(conn, 1, kind, Some(message), None, &payload, None)
    });
    waiting.await.unwrap();
    world.run().await;
    assert_eq!(world.mail_in("Junk"), [1]);
    assert_eq!(world.here().await[&1], (JUNK, Some(400)));
}

/// A server can be so slow that the turn is over while what it refused is
/// halved. Each turn still settles some of it, as the next one begins with all
/// that is left.
#[tokio::test]
async fn a_turn_that_is_over_gets_somewhere() {
    let ways = Ways {
        refusing: [name(8)].into(),
        ..Default::default()
    };
    let mut world = World::new(1..=8, ways).await;
    world.perform(ActionKind::Archive, 1..=8).await;
    let ctx = world.core.sync_ctx();
    let server = imap::capabilities(&mut world.session).await.unwrap();
    imap::select(&mut world.session, "INBOX").await.unwrap();
    for left in [4, 2, 1, 0] {
        let turn = batch::Turn {
            ctx: &ctx,
            config: &world.config,
            ends: Instant::now(),
            processed: 0,
        };
        let mut on_imap = OnImap {
            turn,
            session: &mut world.session,
            server: Some(server),
            away: false,
        };
        let planned = ctx.db.read(|conn| plan(conn, 1)).await.unwrap().folders;
        for InFolder { folder, changes } in planned {
            for ((change, _), mail) in changes {
                let mail = on_imap.turn.claim(mail).await.unwrap();
                on_imap.send(&folder, &change, mail).await.unwrap();
            }
        }
        let waiting = ctx.db.read(|conn| plan(conn, 1)).await.unwrap().folders;
        let waiting = waiting.into_iter().flat_map(|folder| folder.changes);
        assert_eq!(waiting.map(|(_, mail)| mail.len()).sum::<usize>(), left);
    }
    assert_eq!(
        world.outcomes().await,
        [
            outcome("archive", "done", 7),
            outcome("archive", "failed", 1)
        ]
    );
}

/// Without MOVE the mail is copied, and what has a copy is deleted then. If the
/// server doesn't say where the copies are, a look into the other folder does.
#[tokio::test]
async fn mail_is_copied_and_deleted_without_move() {
    for tells_uids in [true, false] {
        let ways = Ways {
            capabilities: "IMAP4rev1 UIDPLUS",
            tells_uids,
            ..Default::default()
        };
        let mut world = World::new(1..=5, ways).await;
        world.perform(ActionKind::Archive, 1..=4).await;
        world.run().await;
        let commands = world.server.commands();
        let commands = commands.iter().map(|command| {
            let end = command.find(" (").unwrap_or(command.len());
            &command[..end]
        });
        let mut expected = vec![
            "SELECT \"INBOX\"",
            "STATUS \"Archive\"",
            "STATUS \"Archive\"",
            "UID COPY 1:4 \"Archive\"",
        ];
        if !tells_uids {
            expected.extend(["SELECT \"Archive\"", "UID FETCH 100:*", "SELECT \"INBOX\""]);
        }
        expected.extend(["UID STORE 1:4 +FLAGS.SILENT", "UID EXPUNGE 1:4"]);
        // Whether they are gone.
        expected.push("UID FETCH 1:4");
        assert_eq!(commands.collect::<Vec<_>>(), expected);
        assert_eq!(world.mail_in("INBOX"), [5]);
        assert_eq!(world.mail_in("Archive"), [1, 2, 3, 4]);
        assert_eq!(world.here().await[&4], (ARCHIVE, Some(103)));
    }
}

/// The connection goes away after the server copied the mail, or later. The
/// next try finds the copies, and makes no more.
#[tokio::test]
async fn mail_is_copied_once() {
    for gone_after in ["UID COPY", "UID STORE", "UID EXPUNGE", "UID FETCH"] {
        let ways = Ways {
            capabilities: "IMAP4rev1 UIDPLUS",
            tells_uids: true,
            gone_after: Some(gone_after),
            ..Default::default()
        };
        let mut world = World::new(1..=4, ways).await;
        world.perform(ActionKind::Archive, 1..=4).await;
        assert!(world.turn().await.is_err());
        world.session = world.server.connect().await;
        world.try_again().await;
        world.run().await;
        assert!(world.mail_in("INBOX").is_empty());
        assert_eq!(world.mail_in("Archive"), [1, 2, 3, 4]);
        assert_eq!(world.outcomes().await, [outcome("archive", "done", 4)]);
        assert_eq!(world.here().await[&4], (ARCHIVE, Some(103)));
    }
}

/// Two messages can have one Message-ID, or none. Each is deleted only for a
/// copy of its own, and one that was there before is none.
#[tokio::test]
async fn each_message_has_a_copy_of_its_own() {
    let ways = Ways {
        capabilities: "IMAP4rev1",
        ..Default::default()
    };
    let mut world = World::new(1..=5, ways).await;
    world.server.change(|mailboxes| {
        for message in &mut mailboxes.get_mut("INBOX").unwrap().1[..4] {
            message.message_id = match message.uid % 2 {
                1 => "twice@test.dev".into(),
                _ => String::new(),
            };
        }
        let before = stored(50, "twice@test.dev", &[]);
        mailboxes.get_mut("Archive").unwrap().1.push(before);
    });
    let names = world.core.db.write(|conn| {
        conn.execute(
            "UPDATE messages SET message_id = CASE uid % 2 WHEN 1 THEN 'twice@test.dev' END
             WHERE uid < 5",
            [],
        )?;
        Ok(())
    });
    names.await.unwrap();
    world.perform(ActionKind::Archive, 1..=4).await;
    world.run().await;

    assert_eq!(world.outcomes().await, [outcome("archive", "done", 4)]);
    let copies = world.server.mailbox("Archive").into_iter();
    let copies = copies.map(|copy| (copy.uid, copy.message_id));
    assert_eq!(
        copies.collect::<Vec<_>>(),
        [
            (50, "twice@test.dev".into()),
            (100, "twice@test.dev".into()),
            (101, String::new()),
            (102, "twice@test.dev".into()),
            (103, String::new()),
        ]
    );
    // This server can't expunge some of the mail alone.
    let inbox = world.server.mailbox("INBOX").into_iter();
    let marked = inbox.map(|message| message.flags == ["\\Deleted"]);
    assert_eq!(marked.collect::<Vec<_>>(), [true, true, true, true, false]);
    let here = world.core.db.read(|conn| {
        let mut statement = conn.prepare("SELECT uid FROM messages ORDER BY id")?;
        let uids = statement.query_map([], |row| row.get(0))?;
        Ok(uids.collect::<rusqlite::Result<Vec<Option<i64>>>>()?)
    });
    let uids = [Some(100), Some(101), Some(102), Some(103), Some(5)];
    assert_eq!(here.await.unwrap(), uids);
}

/// Other mail without a Message-ID can come to the folder before the next try.
/// It is no copy, so the message is copied then, and not lost.
#[tokio::test]
async fn mail_without_a_message_id_is_not_taken_for_a_copy() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        gone_after: Some("UID COPY"),
        ..Default::default()
    };
    let mut world = World::new(1..=1, ways).await;
    let names = world.core.db.write(|conn| {
        conn.execute("UPDATE messages SET message_id = NULL", [])?;
        Ok(())
    });
    names.await.unwrap();
    world.server.change(|mailboxes| {
        mailboxes.get_mut("INBOX").unwrap().1 = vec![stored(1, "", &["\\Flagged"])];
    });
    world.perform(ActionKind::Archive, 1..=1).await;
    assert!(world.turn().await.is_err());
    // The server didn't get to the copy.
    let other = stored(101, "", &[]);
    world.server.change(|mailboxes| {
        *mailboxes.get_mut("Archive").unwrap() = (102, vec![other.clone()]);
    });
    world.session = world.server.connect().await;
    world.try_again().await;
    world.run().await;
    assert!(world.server.mailbox("INBOX").is_empty());
    assert_eq!(
        world.server.mailbox("Archive"),
        [other, stored(102, "", &["\\Flagged"])]
    );
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 1)]);
}

/// The next try goes out in parts. What one part copied is no copy of a message
/// in another, even with the same Message-ID.
#[tokio::test]
async fn a_copy_of_another_part_of_the_move_is_not_taken() {
    for tells_uids in [true, false] {
        let ways = Ways {
            capabilities: "IMAP4rev1 UIDPLUS",
            tells_uids,
            gone_after: Some("UID COPY"),
            ..Default::default()
        };
        let mut world = World::new(1..=30, ways).await;
        world.server.change(|mailboxes| {
            let last = &mut mailboxes.get_mut("INBOX").unwrap().1[29];
            (last.message_id, last.size) = (name(1), 130);
        });
        let names = world.core.db.write(|conn| {
            let same = "UPDATE messages SET message_id = ?1 WHERE uid = 30";
            conn.execute(same, [name(1)])?;
            Ok(())
        });
        names.await.unwrap();
        world.perform(ActionKind::Archive, 1..=30).await;
        assert!(world.turn().await.is_err());
        // The server didn't get to the copies.
        world.server.change(|mailboxes| {
            *mailboxes.get_mut("Archive").unwrap() = (100, Vec::new());
        });
        world.session = world.server.connect().await;
        world.try_again().await;
        world.run().await;
        assert!(world.server.mailbox("INBOX").is_empty());
        let archive = world.server.mailbox("Archive");
        assert_eq!(archive.len(), 30);
        assert_eq!(archive.iter().filter(|mail| mail.size == 130).count(), 1);
        assert_eq!(world.outcomes().await, [outcome("archive", "done", 30)]);
    }
}

/// A mailing list can send a message on under the same Message-ID, and a filter
/// can file that in the folder before the next try. It is no copy, whether the
/// server got to its own or not.
#[tokio::test]
async fn mail_from_a_list_is_not_taken_for_a_copy() {
    for got_there in [true, false] {
        mail_from_a_list(got_there).await;
    }
}

async fn mail_from_a_list(got_there: bool) {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        gone_after: Some("UID COPY"),
        ..Default::default()
    };
    let mut world = World::new(1..=1, ways).await;
    world.perform(ActionKind::Archive, 1..=1).await;
    assert!(world.turn().await.is_err());
    let listed = Stored {
        size: 150,
        ..stored(100, &name(1), &[])
    };
    let copy = stored(101, &name(1), &[]);
    world.server.change(|mailboxes| {
        *mailboxes.get_mut("Archive").unwrap() = match got_there {
            true => (102, vec![listed.clone(), copy.clone()]),
            false => (101, vec![listed.clone()]),
        };
    });
    world.session = world.server.connect().await;
    world.try_again().await;
    world.run().await;
    assert!(world.server.mailbox("INBOX").is_empty());
    assert_eq!(world.server.mailbox("Archive"), [listed, copy]);
    assert_eq!(world.here().await[&1], (ARCHIVE, Some(101)));
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 1)]);
}

/// A refused copy leaves none behind, so the next try has none to look for.
#[tokio::test]
async fn no_copies_are_looked_for_after_a_refusal() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        answers: vec![("UID COPY", "NO [UNAVAILABLE] Storage is down")],
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    world.perform(ActionKind::Archive, 1..=2).await;
    world.run().await;
    assert_eq!(world.outcomes().await, [outcome("archive", "pending", 2)]);
    let noted = world.core.db.read(|conn| {
        Ok(conn.query_row(
            "SELECT count(json_extract(payload, '$.copiesStart')) FROM pending_actions",
            [],
            |row| row.get::<_, i64>(0),
        )?)
    });
    assert_eq!(noted.await.unwrap(), 0);
}

/// Some servers say OK to copying a message and don't. It stays where it is,
/// and the others move.
#[tokio::test]
async fn mail_without_a_copy_stays() {
    for tells_uids in [true, false] {
        let ways = Ways {
            capabilities: "IMAP4rev1 UIDPLUS",
            tells_uids,
            skipping: [name(2)].into(),
            ..Default::default()
        };
        let mut world = World::new(1..=4, ways).await;
        world.perform(ActionKind::Archive, 1..=4).await;
        world.run().await;
        assert_eq!(world.server.mailbox("INBOX"), [stored(2, &name(2), &[])]);
        assert_eq!(world.mail_in("Archive"), [1, 3, 4]);
        assert_eq!(
            world.outcomes().await,
            [
                outcome("archive", "done", 3),
                outcome("archive", "failed", 1)
            ]
        );
        let here = world.here().await;
        assert_eq!(here[&2], (INBOX, Some(2)));
        assert_eq!(here[&3], (ARCHIVE, Some(101)));
    }
}

/// Some servers copy a message, say OK to deleting the original and keep it.
/// That one didn't move. It is copied once, and the others move.
#[tokio::test]
async fn mail_that_the_server_keeps_did_not_move() {
    for (capabilities, tells_uids) in [
        ("IMAP4rev1 UIDPLUS", true),
        ("IMAP4rev1 UIDPLUS", false),
        ("IMAP4rev1", false),
    ] {
        let ways = Ways {
            capabilities,
            tells_uids,
            keeping: [name(2), name(3)].into(),
            ..Default::default()
        };
        let mut world = World::new(1..=5, ways).await;
        world.perform(ActionKind::Archive, 1..=5).await;
        world.run().await;
        let mut inbox = world.server.mailbox("INBOX");
        inbox.retain(|message| message.flags != ["\\Deleted"]);
        assert_eq!(inbox, [stored(2, &name(2), &[]), stored(3, &name(3), &[])]);
        assert_eq!(world.mail_in("Archive"), [1, 2, 3, 4, 5]);
        assert_eq!(
            world.outcomes().await,
            [
                outcome("archive", "done", 3),
                outcome("archive", "failed", 2)
            ]
        );
        let here = world.here().await;
        assert_eq!(here[&2], (INBOX, Some(2)));
        assert_eq!(here[&4], (ARCHIVE, Some(103)));
    }
}

/// The server copies one of these and keeps it, and doesn't copy another. The
/// first isn't copied again when that one is, though it has no Message-ID.
#[tokio::test]
async fn mail_that_the_server_keeps_is_copied_once() {
    for tells_uids in [true, false] {
        let ways = Ways {
            capabilities: "IMAP4rev1 UIDPLUS",
            tells_uids,
            keeping: [String::new()].into(),
            skipping: [name(3)].into(),
            ..Default::default()
        };
        let mut world = World::new(1..=4, ways).await;
        world.server.change(|mailboxes| {
            let second = &mut mailboxes.get_mut("INBOX").unwrap().1[1];
            second.message_id = String::new();
        });
        let names = world.core.db.write(|conn| {
            conn.execute("UPDATE messages SET message_id = NULL WHERE uid = 2", [])?;
            Ok(())
        });
        names.await.unwrap();
        world.perform(ActionKind::Archive, 1..=4).await;
        world.run().await;
        assert_eq!(
            world.server.mailbox("INBOX"),
            [stored(2, "", &[]), stored(3, &name(3), &[])]
        );
        let archive = world.server.mailbox("Archive").into_iter();
        let archive = archive.map(|mail| mail.message_id).collect::<Vec<_>>();
        assert_eq!(archive, [name(1), String::new(), name(4)]);
        assert_eq!(
            world.outcomes().await,
            [
                outcome("archive", "done", 2),
                outcome("archive", "failed", 2)
            ]
        );
    }
}

/// A server can refuse to say whether the originals are gone. The mail isn't
/// shown as moved then until the next sync, and it is copied once.
#[tokio::test]
async fn mail_the_server_says_nothing_of_is_copied_once() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        tells_uids: true,
        answers: vec![("UID FETCH", "NO [CANNOT] Not now")],
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    world.perform(ActionKind::Archive, 1..=2).await;
    world.run().await;
    assert!(world.mail_in("INBOX").is_empty());
    assert_eq!(world.mail_in("Archive"), [1, 2]);
    assert_eq!(world.outcomes().await, [outcome("archive", "failed", 2)]);
}

/// A server that doesn't expunge leaves the originals marked as deleted, and
/// the mail moved all the same.
#[tokio::test]
async fn mail_that_stays_marked_as_deleted_moved() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        expunges: false,
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    world.perform(ActionKind::Archive, 1..=2).await;
    world.run().await;
    let marked = [1, 2].map(|uid| stored(uid, &name(uid), &["\\Deleted"]));
    assert_eq!(world.server.mailbox("INBOX"), marked);
    assert_eq!(world.mail_in("Archive"), [1, 2]);
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 2)]);
}

/// A message whose UID isn't known here goes by itself, and is as safe then.
#[tokio::test]
async fn mail_moved_alone_is_copied_once_and_checked() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        keeping: [name(2)].into(),
        skipping: [name(3)].into(),
        gone_after: Some("UID COPY"),
        ..Default::default()
    };
    let mut world = World::new(1..=3, ways).await;
    let unknown = world.core.db.write(|conn| {
        conn.execute("UPDATE messages SET uid = NULL", [])?;
        Ok(())
    });
    unknown.await.unwrap();
    world.perform(ActionKind::Archive, 1..=3).await;
    assert!(world.turn().await.is_err());
    world.session = world.server.connect().await;
    world.try_again().await;
    world.run().await;
    assert_eq!(
        world.server.mailbox("INBOX"),
        [stored(2, &name(2), &[]), stored(3, &name(3), &[])]
    );
    assert_eq!(world.mail_in("Archive"), [1, 2]);
    assert_eq!(
        world.outcomes().await,
        [
            outcome("archive", "done", 1),
            outcome("archive", "failed", 2)
        ]
    );
    let here = world.here().await;
    assert_eq!(here[&1], (ARCHIVE, Some(100)));
    // Where the server has them, though that wasn't known before.
    assert_eq!(here[&2], (INBOX, Some(2)));
    assert_eq!(here[&3], (INBOX, Some(3)));
}

/// Mail that the server keeps isn't deleted for good, so it stays here too.
#[tokio::test]
async fn mail_that_the_server_keeps_stays_in_trash() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        tells_uids: true,
        ..Default::default()
    };
    let mut world = World::new(1..=3, ways).await;
    world.perform(ActionKind::Trash, 1..=3).await;
    world.run().await;
    world.server.now(|ways| ways.keeping = [name(2)].into());
    world.perform(ActionKind::DeletePermanently, 1..=3).await;
    world.run().await;
    assert_eq!(world.mail_in("Trash"), [2]);
    assert_eq!(
        world.here().await,
        BTreeMap::from([(2, (TRASH, Some(201)))])
    );
    let outcomes = world.outcomes().await;
    assert!(outcomes.contains(&outcome("delete_permanently", "failed", 1)));
}

/// Mail that is only marked as deleted isn't deleted for good either.
#[tokio::test]
async fn mail_that_is_only_marked_is_not_deleted_for_good() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    world.perform(ActionKind::Trash, 1..=2).await;
    world.run().await;
    world.server.now(|ways| ways.expunges = false);
    world.perform(ActionKind::DeletePermanently, 1..=2).await;
    world.run().await;
    let marked = [1, 2].map(|uid| stored(199 + uid, &name(uid), &["\\Deleted"]));
    assert_eq!(world.server.mailbox("Trash"), marked);
    assert_eq!(world.here().await.len(), 2);
    let outcomes = world.outcomes().await;
    assert!(outcomes.contains(&outcome("delete_permanently", "failed", 2)));
}

/// A folder that takes mail can be closed otherwise. The mail goes there one by
/// one, as its copies can't be found. So the originals stay, marked as deleted.
#[tokio::test]
async fn mail_goes_to_a_closed_folder_without_move() {
    let ways = Ways {
        capabilities: "IMAP4rev1 UIDPLUS",
        answers: vec![("STATUS", "NO [NOPERM] Access denied")],
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    world.perform(ActionKind::Archive, 1..=2).await;
    world.run().await;
    let marked = [1, 2].map(|uid| stored(uid, &name(uid), &["\\Deleted"]));
    assert_eq!(world.server.mailbox("INBOX"), marked);
    assert_eq!(world.mail_in("Archive"), [1, 2]);
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 2)]);
    let commands = world.server.commands();
    assert!(commands.contains(&"UID COPY 2 \"Archive\"".into()));
}

/// The connection goes away before the server says that it moved the mail. Undo
/// brings the mail back there too, also if the server didn't get to it.
#[tokio::test]
async fn undo_reaches_the_server_after_a_lost_answer() {
    for got_there in [true, false] {
        for alone in [true, false] {
            let ways = Ways {
                gone_after: Some("UID MOVE"),
                ..Default::default()
            };
            let mut world = World::new(1..=2, ways).await;
            if alone {
                // Without a UID here each goes by itself.
                let unknown = world.core.db.write(|conn| {
                    conn.execute("UPDATE messages SET uid = NULL", [])?;
                    Ok(())
                });
                unknown.await.unwrap();
            }
            let archived = world.perform(ActionKind::Archive, 1..=2).await;
            assert!(world.turn().await.is_err());
            let before = world.server.mailbox("Archive").len();
            assert_eq!(before, if alone { 1 } else { 2 });
            if !got_there {
                world.server.change(|mailboxes| {
                    mailboxes.get_mut("Archive").unwrap().1.clear();
                    mailboxes.get_mut("INBOX").unwrap().1 =
                        vec![stored(1, &name(1), &[]), stored(2, &name(2), &[])];
                });
            }
            assert!(world.core.undo_actions(archived).await.unwrap());
            world.session = world.server.connect().await;
            world.try_again().await;
            world.run().await;

            let mut inbox = world.mail_in("INBOX");
            inbox.sort_unstable();
            assert_eq!(inbox, [1, 2], "{got_there} {alone}");
            assert!(world.mail_in("Archive").is_empty());
            for (_, (folder, _)) in world.here().await {
                assert_eq!(folder, INBOX);
            }
            let outcomes = world.outcomes().await;
            assert!(
                outcomes.iter().all(|(_, state, _)| state != "failed"),
                "{outcomes:?}"
            );
        }
    }
}

/// The same for a mark, which the server only has to be told again.
#[tokio::test]
async fn undo_of_a_mark_reaches_the_server_after_a_lost_answer() {
    let ways = Ways {
        gone_after: Some("UID STORE"),
        ..Default::default()
    };
    let mut world = World::new(1..=2, ways).await;
    let marked = world.perform(ActionKind::Star, 1..=2).await;
    assert!(world.turn().await.is_err());
    let starred = [1, 2].map(|uid| stored(uid, &name(uid), &["\\Flagged"]));
    assert_eq!(world.server.mailbox("INBOX"), starred);
    assert!(world.core.undo_actions(marked).await.unwrap());
    world.session = world.server.connect().await;
    world.try_again().await;
    world.run().await;
    let plain = [1, 2].map(|uid| stored(uid, &name(uid), &[]));
    assert_eq!(world.server.mailbox("INBOX"), plain);
}

/// `$muted` goes to the folders that keep it. Elsewhere the choice stays this
/// device's, whether the UIDs are known or not.
#[tokio::test]
async fn mute_goes_where_the_folder_keeps_it() {
    for (permanent, kept) in [
        (Some("\\Seen \\*"), true),
        (Some("\\Seen $Muted"), true),
        (Some("\\Seen"), false),
        (None, false),
    ] {
        for uid_validity in [7, 8] {
            let ways = Ways {
                permanent,
                uid_validity,
                ..Default::default()
            };
            let mut world = World::new(1..=1, ways).await;
            let threads = world.core.db.read(|conn| {
                let mut threads = conn.prepare("SELECT id FROM threads WHERE id = 1")?;
                let threads = threads.query_map([], |row| row.get(0))?;
                Ok(threads.collect::<rusqlite::Result<Vec<i64>>>()?)
            });
            let threads = threads.await.unwrap();
            let done = world.core.ignore_threads(threads).await.unwrap();
            world.run().await;
            let flags = |world: &World| world.server.mailbox("INBOX")[0].flags.clone();
            let case = format!("{permanent:?} {uid_validity}");
            let there: &[&str] = if kept { &["$muted"] } else { &[] };
            assert_eq!(flags(&world), there, "{case}");
            world.core.undo_ignore(done).await.unwrap();
            world.run().await;
            assert!(flags(&world).is_empty(), "{case}");
            let outcomes = world.outcomes().await;
            assert!(
                outcomes.iter().all(|(_, state, _)| state == "done"),
                "{case} {outcomes:?}"
            );
            let commands = world.server.commands();
            let stored = commands.iter().any(|command| command.contains("STORE"));
            assert_eq!(stored, kept, "{case} {commands:?}");
        }
    }
}

/// Undo of labels changes just what they changed: mail that had one keeps
/// it, and so does mail that got another one since. One that was deleted
/// since stays off, and the rest comes back.
#[tokio::test]
async fn undo_of_labels_gives_each_message_what_it_had() {
    let mut world = World::new(1..=3, Ways::default()).await;
    let labels = world.core.db.write(|conn| {
        let save = |name| -> Result<i64> {
            Ok(repo::labels::save(conn, None, name, "#123456", 0, Some(1))?.id)
        };
        Ok([save("Work")?, save("Trip")?, save("Later")?])
    });
    let [work, trip, later] = labels.await.unwrap();
    let label = |id| ActionParams {
        label_id: Some(id),
        ..Default::default()
    };
    let (add, remove) = (ActionKind::AddLabel, ActionKind::RemoveLabel);
    let on_server = |world: &World| {
        let inbox = world.server.mailbox("INBOX");
        inbox.into_iter().map(|mail| mail.flags).collect::<Vec<_>>()
    };
    world.perform_with(add, [2], label(work)).await;
    world.perform_with(add, [3], label(trip)).await;
    world.run().await;

    let added = world.perform_with(add, 1..=3, label(work)).await;
    assert_eq!(added.len(), 2);
    world.run().await;
    world.perform_with(add, [1], label(later)).await;
    assert!(world.core.undo_actions(added).await.unwrap());
    world.run().await;
    assert_eq!(
        on_server(&world),
        [vec!["later"], vec!["work"], vec!["trip"]]
    );

    let mut removed = world.perform_with(remove, 1..=3, label(work)).await;
    removed.extend(world.perform_with(remove, 1..=3, label(trip)).await);
    assert_eq!(removed.len(), 2);
    world.run().await;
    let deleted = world
        .core
        .db
        .write(move |conn| repo::labels::delete(conn, trip));
    deleted.await.unwrap();
    let undone = world.core.undo_actions(removed).await;
    assert!(
        matches!(&undone, Err(CoreError::NotFound(why)) if why == repo::labels::GONE),
        "{undone:?}"
    );
    world.run().await;
    assert_eq!(on_server(&world), [vec!["later"], vec!["work"], vec![]]);
}

/// An account that archives by month. Its first message is of June 2026 and
/// its second of May.
async fn by_month() -> World {
    let world = World::new(1..=3, Ways::default()).await;
    let dated = world.core.db.write(|conn| {
        conn.execute_batch(
            "UPDATE folders SET delimiter = '.';
             UPDATE messages SET date = 1781524800000 WHERE uid = 1;
             UPDATE messages SET date = 1778846400000 WHERE uid = 2;
             UPDATE messages SET internal_date = date;",
        )?;
        Ok(())
    });
    dated.await.unwrap();
    let by_month = archive_by_date::ArchiveBy::Month;
    world.core.set_archive_by(1, by_month).await.unwrap();
    world
}

/// A turn that is over makes one folder by date and leaves the others to the
/// next. What waits for them holds up only what comes after it for the same
/// message.
#[tokio::test]
async fn folders_by_date_are_made_over_several_turns() {
    let mut world = by_month().await;
    let june = world.perform(ActionKind::Archive, [1]).await;
    world.perform(ActionKind::Archive, [2]).await;
    world.perform(ActionKind::MarkRead, [2]).await;
    let read = world.perform(ActionKind::MarkRead, [3]).await;

    let ctx = world.core.sync_ctx();
    let server = archive_by_date::Server::Imap(&mut world.session);
    archive_by_date::make_folders(&ctx, &world.config, server, Instant::now())
        .await
        .unwrap();
    let made = |world: &World| {
        let names = world.server.mailboxes().into_keys();
        names
            .filter(|name| name.contains("2026-"))
            .collect::<Vec<_>>()
    };
    let (may_folder, june_folder) = ("Archive.2026.2026-05", "Archive.2026.2026-06");
    assert_eq!(made(&world), [june_folder]);
    let planned = ctx.db.read(|conn| plan(conn, 1)).await.unwrap();
    assert!(planned.alone.is_empty());
    let folders = planned.folders.into_iter();
    let mut planned = folders
        .flat_map(|folder| folder.changes.into_values().flatten())
        .flat_map(|changed| actions_of(vec![changed]))
        .map(|action| action.id)
        .collect::<Vec<_>>();
    planned.sort();
    assert_eq!(planned, [june, read].concat());

    world.run().await;
    assert_eq!(made(&world), [may_folder, june_folder]);
    assert_eq!(world.server.mailbox(june_folder).len(), 1);
    assert_eq!(world.server.mailbox(may_folder).len(), 1);
    assert_eq!(
        world.outcomes().await,
        [
            outcome("archive", "done", 2),
            outcome("mark_read", "done", 2)
        ]
    );
}

/// Once the tries at one folder are used up, no mail waits for any other: the
/// server can't make folders now. One that it refuses for good is that one
/// alone.
#[tokio::test]
async fn a_server_that_makes_no_folder_is_not_asked_for_each() {
    let mut world = by_month().await;
    world.perform(ActionKind::Archive, [1, 2]).await;
    let busy = ("CREATE", "NO [UNAVAILABLE] Later");
    world.server.now(|ways| ways.answers = vec![busy]);
    for _ in 0..3 {
        world.turn().await.unwrap_err();
        assert_eq!(world.server.mailbox("INBOX").len(), 3);
    }
    world.run().await;
    assert_eq!(world.server.mailbox("Archive").len(), 2);
    assert!(world.core.archive_by(1).await.unwrap().refused.is_some());

    let mut world = by_month().await;
    world.perform(ActionKind::Archive, [1, 2]).await;
    let never = ("CREATE \"Archive.2026.2026-06", "NO [NOPERM] No");
    world.server.now(|ways| ways.answers = vec![never]);
    world.run().await;
    assert_eq!(world.server.mailbox("Archive").len(), 1);
    assert_eq!(world.server.mailbox("Archive.2026.2026-05").len(), 1);
}

/// Undo brings mail back at once from a folder by date that was made for it.
/// The folder was never read, so what the server says of the move, if it says
/// anything, is all that is known of its mail.
#[tokio::test]
async fn undo_brings_mail_back_from_a_folder_made_for_it() {
    for tells_uids in [true, false] {
        let mut world = by_month().await;
        world.server.now(|ways| {
            ways.tells_uids = tells_uids;
            // One of the two has to do.
            ways.searches_headers = !tells_uids;
        });
        let archived = world.perform(ActionKind::Archive, [1, 2]).await;
        world.run().await;
        assert_eq!(world.mail_in("INBOX"), [3]);
        let here = world.here().await;
        for uid in [1, 2] {
            assert_eq!(here[&uid].1, tells_uids.then_some(1), "{uid}");
        }
        // The first sync of the folders still has all else to do.
        let states = world.core.db.read(|conn| {
            let folders = repo::folders::list(conn, Some(1))?.into_iter();
            Ok(folders
                .filter(|folder| folder.path.contains("2026-"))
                .map(|folder| {
                    let read = (folder.uidnext, folder.last_seen_uid, folder.backfill_cursor);
                    (folder.uidvalidity, read, folder.backfill_done)
                })
                .collect::<Vec<_>>())
        });
        let state = (tells_uids.then_some(7), (None, 0, None), false);
        assert_eq!(states.await.unwrap(), [state, state]);

        assert!(world.core.undo_actions(archived).await.unwrap());
        world.run().await;
        let mut inbox = world.mail_in("INBOX");
        inbox.sort_unstable();
        assert_eq!(inbox, [1, 2, 3], "{tells_uids}");
        let outcomes = world.outcomes().await;
        assert!(
            outcomes.iter().all(|(_, state, _)| state == "done"),
            "{outcomes:?}"
        );
    }
}

/// Mail that another device archived already is known by its UID in the
/// folder it is in, also when that was never read here.
#[tokio::test]
async fn mail_that_is_there_already_has_its_uid_in_an_unread_folder() {
    let mut world = World::new(1..=2, Ways::default()).await;
    let unknown = world.core.db.write(|conn| {
        conn.execute_batch(
            "UPDATE messages SET uid = NULL WHERE uid = 1;
             UPDATE folders SET uidvalidity = NULL WHERE id = 2;",
        )?;
        Ok(())
    });
    unknown.await.unwrap();
    world.server.change(|mailboxes| {
        let message = mailboxes.get_mut("INBOX").unwrap().1.remove(0);
        *mailboxes.get_mut("Archive").unwrap() = (
            101,
            vec![Stored {
                uid: 100,
                ..message
            }],
        );
    });
    world.perform(ActionKind::Archive, [1]).await;
    world.run().await;
    assert_eq!(world.outcomes().await, [outcome("archive", "done", 1)]);
    assert_eq!(world.here().await[&1], (ARCHIVE, Some(100)));
    let archive = world.core.db.read(|conn| repo::folders::get(conn, ARCHIVE));
    assert_eq!(archive.await.unwrap().unwrap().uidvalidity, Some(7));
}

/// Mail is found again on a server that neither says where it moved mail to
/// nor looks at Message-IDs when it searches. The newest mail of the folder is
/// read for that, once for all that is looked for until new mail comes there.
#[tokio::test]
async fn mail_is_found_where_the_search_skips_message_ids() {
    let ways = Ways {
        searches_headers: false,
        ..Default::default()
    };
    let mut world = World::new(1..=3, ways).await;
    world.server.change(|mailboxes| {
        let older = (2001..=3200).map(|uid| stored(uid, &format!("older-{uid}@test.dev"), &[]));
        *mailboxes.get_mut("Archive").unwrap() = (3201, older.collect());
    });
    let archived = world.perform(ActionKind::Archive, 1..=3).await;
    world.run().await;
    assert!(world.mail_in("INBOX").is_empty());
    assert_eq!(world.here().await[&1], (ARCHIVE, None));

    assert!(world.core.undo_actions(archived).await.unwrap());
    world.server.commands();
    world.run().await;
    let mut inbox = world.mail_in("INBOX");
    inbox.sort_unstable();
    assert_eq!(inbox, [1, 2, 3]);
    assert_eq!(world.server.mailbox("Archive").len(), 1200);
    let read = |world: &World| {
        let commands = world.server.commands().into_iter();
        let read = commands.filter_map(|command| {
            let rest = command.strip_prefix("UID FETCH ")?;
            let (set, _) = rest.split_once(" (UID FLAGS RFC822.SIZE BODY")?;
            Some(set.to_owned())
        });
        read.collect::<Vec<_>>()
    };
    // The newest thousand of 1,203 messages.
    assert_eq!(read(&world), ["2204:*"]);

    let archived = world.perform(ActionKind::Archive, [1]).await;
    world.run().await;
    assert_eq!(read(&world), ["1:*"], "the Inbox");
    assert!(world.core.undo_actions(archived).await.unwrap());
    world.run().await;
    let mut inbox = world.mail_in("INBOX");
    inbox.sort_unstable();
    assert_eq!(inbox, [1, 2, 3], "after new mail came to the archive");
    assert_eq!(read(&world), ["2202:*"]);
}
