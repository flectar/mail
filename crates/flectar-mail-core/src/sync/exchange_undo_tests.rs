//! Undo of a change whose answer never came (#1365).

use super::*;

/// A mailbox with a message in its Inbox, `m-1`.
fn one() -> Mailbox {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    mailbox
}

/// Another message, `m-2`, that is like `m-1` but for its subject.
fn twin(mailbox: &Mailbox, folder: &str, subject: &str) -> Mail {
    Mail {
        id: "m-2".into(),
        folder: folder.into(),
        subject: subject.into(),
        ..mailbox.item("m-1").unwrap()
    }
}

impl Fixture {
    /// The first sync, and the row of `m-1`.
    async fn first(&mut self) -> i64 {
        self.pass().await;
        self.message_id("m-1").await.unwrap()
    }

    /// What is due goes out over a connection that breaks.
    async fn broken_off(&self) {
        let went = run_actions(&self.ctx, &self.config, &self.session.client, &mut false).await;
        went.expect_err("the connection broke");
    }

    /// All that waits goes out, and then the mailbox is read. Returns whether
    /// the changes asked for that.
    async fn settle(&mut self) -> bool {
        self.due_now().await;
        let (client, mut asked) = (&self.session.client, false);
        let went = run_actions(&self.ctx, &self.config, client, &mut asked).await;
        self.pass().await;
        went.unwrap();
        asked
    }

    async fn due_now(&self) {
        let due = self.ctx.db.write(|conn| {
            let sql = "UPDATE pending_actions SET not_before = NULL WHERE state = 'pending'";
            Ok(conn.execute(sql, [])?)
        });
        due.await.unwrap();
    }

    /// The action of this kind waits for its next try.
    async fn later(&self, kind: &'static str) {
        let later = self.ctx.db.write(move |conn| {
            let sql = "UPDATE pending_actions SET not_before = ?1 WHERE kind = ?2";
            Ok(conn.execute(sql, rusqlite::params![now_ms() + 60_000, kind])?)
        });
        assert_eq!(later.await.unwrap(), 1);
    }

    /// Deletes a folder on the server and then here, as the app does.
    async fn delete_folder(&self, path: &str) {
        let (account_id, folder) = (self.config.id, self.folder_id(path).await);
        let tree = self.ctx.db.read(move |conn| {
            let protocol = crate::models::MailProtocol::Exchange;
            repo::folders::ServerTree::load(conn, account_id, protocol, folder)
        });
        let tree = tree.await.unwrap();
        crate::sync::exchange_actions::delete_folder(&self.ctx, &self.config, &tree)
            .await
            .unwrap();
        crate::sync::delete_folder_tree(&self.ctx, crate::sync::FolderTree::Server(tree))
            .await
            .unwrap();
    }

    async fn empty_trash(&self) {
        let trash = self.folder_id("Deleted Items").await;
        let account_id = self.config.id;
        let queued = self
            .ctx
            .db
            .write(move |conn| repo::actions::enqueue_empty_trash(conn, account_id, trash));
        queued.await.unwrap();
    }

    /// Puts the move to Trash in `state`.
    async fn trashing(&self, state: &'static str) {
        let set = self.ctx.db.write(move |conn| {
            let sql = "UPDATE pending_actions SET state = ?1 WHERE kind = 'trash'";
            Ok(conn.execute(sql, [state])?)
        });
        set.await.unwrap();
    }

    /// All that waits goes out, and the message `id` is in the Inbox then, here
    /// and on the server, with nothing left to do.
    async fn is_back(&mut self, mailbox: &Mailbox, id: i64) {
        assert!(!self.settle().await);
        let [there] = <[Mail; 1]>::try_from(mailbox.items_in("f-inbox")).unwrap();
        assert!(mailbox.items_in("f-archive").is_empty());
        assert_eq!(self.message_id(&there.id).await, Some(id));
        assert_eq!(self.messages().await, [kept("Inbox", "Plan", false, false)]);
        assert!(self.unfinished().await.is_empty());
    }

    /// How many actions failed.
    async fn failed(&self) -> usize {
        let unfinished = self.unfinished().await.into_iter();
        unfinished.filter(|(_, state, _)| state == "failed").count()
    }
}

/// Undo brings a message back on the server too, whether the move got there or
/// not, and also when a sync ran in between.
#[tokio::test]
async fn undo_reaches_the_server_after_a_lost_answer() {
    for (got_there, synced) in [(true, false), (true, true), (false, false), (false, true)] {
        let mailbox = one();
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        fixture.act(id, ActionKind::Archive, None).await;
        if got_there {
            mailbox.lose_answer_to("MoveItem");
        } else {
            mailbox.hang_up_on("MoveItem");
        }
        fixture.broken_off().await;
        if synced {
            fixture.pass().await;
        }
        assert!(fixture.undo().await);
        assert!(!fixture.settle().await);
        let [there] = <[Mail; 1]>::try_from(mailbox.items_in("f-inbox")).unwrap();
        assert!(mailbox.items_in("f-archive").is_empty());
        assert_eq!(
            fixture.messages().await,
            [kept("Inbox", "Plan", false, false)],
            "{got_there} {synced}"
        );
        assert_eq!(fixture.message_id(&there.id).await, Some(id));
        assert_eq!(fixture.failed().await, 0);
        assert!(mailbox.deletions().is_empty());
    }
}

/// The same when the answer to the move back is lost too.
#[tokio::test]
async fn undo_whose_own_answer_is_lost_still_ends_well() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    mailbox.lose_answer_to("MoveItem");
    fixture.broken_off().await;
    assert!(fixture.undo().await);
    mailbox.lose_answer_to("MoveItem");
    fixture.broken_off().await;
    assert_eq!(mailbox.requests("MoveItem").len(), 2);
    fixture.settle().await;
    assert_eq!(mailbox.requests("MoveItem").len(), 2);
    let [there] = <[Mail; 1]>::try_from(mailbox.items_in("f-inbox")).unwrap();
    assert_eq!(fixture.message_id(&there.id).await, Some(id));
    assert_eq!(fixture.failed().await, 0);
}

/// Different mail can go out under one Message-ID. What differs in its subject
/// isn't taken for the message.
#[tokio::test]
async fn undo_tells_mail_with_the_same_message_id_apart() {
    let mailbox = one();
    let other = twin(&mailbox, "f-archive", "Another plan");
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    mailbox.lose_answer_to("MoveItem");
    fixture.broken_off().await;
    mailbox.add_item(other);
    assert!(fixture.undo().await);
    fixture.settle().await;
    let [back] = <[Mail; 1]>::try_from(mailbox.items_in("f-inbox")).unwrap();
    assert_eq!(back.subject, "Plan");
    assert_eq!(fixture.message_id(&back.id).await, Some(id));
    let [other] = <[Mail; 1]>::try_from(mailbox.items_in("f-archive")).unwrap();
    assert_eq!(other.id, "m-2");
    assert_eq!(fixture.failed().await, 0);
}

/// Of two that are alike in everything, nobody can tell which one was moved. So
/// neither moves, Undo fails, and the mail shows where the server has it.
#[tokio::test]
async fn undo_moves_nothing_when_two_messages_match() {
    let mailbox = one();
    let alike = twin(&mailbox, "f-archive", "Plan");
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    mailbox.lose_answer_to("MoveItem");
    fixture.broken_off().await;
    mailbox.add_item(alike);
    assert!(fixture.undo().await);
    fixture.events();
    assert!(fixture.settle().await, "every folder is read again");
    assert_eq!(mailbox.requests("MoveItem").len(), 1);
    assert_eq!(mailbox.items_in("f-archive").len(), 2);
    assert_eq!(
        fixture.messages().await,
        [
            kept("Archive", "Plan", false, false),
            kept("Archive", "Plan", false, false)
        ]
    );
    assert_eq!(fixture.failed().await, 1);
    let events = fixture.events();
    let told = events
        .iter()
        .any(|event| matches!(event, CoreEvent::ActionState { state, .. } if state == "failed"));
    assert!(told, "the app hears that Undo failed");
    let why = events.into_iter().find_map(|event| match event {
        CoreEvent::ChangeFailed { why, .. } => Some(why),
        _ => None,
    });
    assert_eq!(why, Some(crate::events::ChangeFailure::MovedOn));
}

/// One that was here before the move isn't the message that moved, however
/// alike they are. So Undo brings back the right one, also when a sync has found
/// that in between, and nothing if another device deleted it.
#[tokio::test]
async fn undo_leaves_mail_alone_that_was_here_before_the_move() {
    for (gone, synced) in [(false, false), (false, true), (true, false), (true, true)] {
        let mailbox = one();
        mailbox.add_item(twin(&mailbox, "f-archive", "Plan"));
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        let other = fixture.message_id("m-2").await.unwrap();
        fixture.act(id, ActionKind::Archive, None).await;
        if gone {
            mailbox.hang_up_on("MoveItem");
        } else {
            mailbox.lose_answer_to("MoveItem");
        }
        fixture.broken_off().await;
        if gone {
            mailbox.delete_item("m-1");
        }
        if synced {
            fixture.pass().await;
        }
        assert!(fixture.undo().await);
        fixture.settle().await;
        let [kept] = <[Mail; 1]>::try_from(mailbox.items_in("f-archive")).unwrap();
        assert_eq!(kept.id, "m-2", "{gone} {synced}");
        assert_eq!(fixture.message_id("m-2").await, Some(other));
        let back = mailbox.items_in("f-inbox");
        assert_eq!(back.len(), usize::from(!gone), "{gone} {synced}");
        if let [back] = &back[..] {
            assert_eq!(fixture.message_id(&back.id).await, Some(id));
        }
        assert_eq!(fixture.failed().await, usize::from(gone));
    }
}

/// Undo comes while the move is tried again, and the server is asked where the
/// message is. It never made the move, so that goes out first, and Undo after
/// it.
#[tokio::test]
async fn undo_while_the_server_is_asked_goes_out_last() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    mailbox.hang_up_on("MoveItem");
    fixture.broken_off().await;
    fixture.due_now().await;
    let client = &fixture.session.client;
    assert!(!fixture.undo_meanwhile(client).await.unwrap());
    fixture.is_back(&mailbox, id).await;
}

/// Undo comes during the first try, for which no connection comes about. So the
/// move still goes out before it.
#[tokio::test]
async fn undo_during_a_try_without_a_connection_goes_out_last() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    // Nothing listens there any more.
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let away = AccountConfig {
        ews_url: format!("https://127.0.0.1:{port}/EWS/Exchange.asmx"),
        ..fixture.config.clone()
    };
    let away = super::super::Mailbox::open(&fixture.ctx, &away).await;
    let error = fixture.undo_meanwhile(&away.unwrap()).await.unwrap_err();
    assert!(matches!(error, CoreError::NotConnected(_)), "{error:?}");
    assert!(mailbox.requests("MoveItem").is_empty());
    fixture.is_back(&mailbox, id).await;
}

/// Another device deleted the message meanwhile, so there is nothing to take
/// back, and Undo says so.
#[tokio::test]
async fn undo_fails_when_the_message_is_gone() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    mailbox.hang_up_on("MoveItem");
    fixture.broken_off().await;
    mailbox.delete_item("m-1");
    assert!(fixture.undo().await);
    fixture.settle().await;
    assert_eq!(fixture.failed().await, 1);
    assert!(fixture.messages().await.is_empty());
}

/// The app tries the move again by itself. It finds the message where the first
/// try took it, and Undo still works.
#[tokio::test]
async fn a_move_tried_again_finds_its_message() {
    for synced in [false, true] {
        let mailbox = one();
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        fixture.act(id, ActionKind::Archive, None).await;
        fixture.act(id, ActionKind::Star, None).await;
        mailbox.lose_answer_to("MoveItem");
        fixture.broken_off().await;
        if synced {
            fixture.pass().await;
        }
        fixture.settle().await;
        assert_eq!(mailbox.requests("MoveItem").len(), 1);
        let [there] = <[Mail; 1]>::try_from(mailbox.items_in("f-archive")).unwrap();
        assert!(there.flagged);
        assert_eq!(fixture.message_id(&there.id).await, Some(id), "{synced}");
        assert_eq!(
            fixture.messages().await,
            [kept("Archive", "Plan", false, true)]
        );
        assert!(fixture.unfinished().await.is_empty());

        let archived = fixture.ctx.db.write(|conn| {
            let sql = "SELECT id FROM pending_actions WHERE kind = 'archive'";
            let archived = conn.query_row(sql, [], |row| row.get(0))?;
            Ok(crate::revert_actions(conn, &[archived])?.any)
        });
        assert!(archived.await.unwrap());
        fixture.settle().await;
        assert_eq!(mailbox.items_in("f-inbox").len(), 1);
        assert_eq!(
            fixture.messages().await,
            [kept("Inbox", "Plan", false, true)]
        );
    }
}

/// An Empty Trash that waits doesn't delete what Undo takes out of Trash. Once
/// that fails, it ends without deleting anything.
#[tokio::test]
async fn emptying_trash_waits_for_an_undo_after_a_lost_answer() {
    for alike in [false, true] {
        let mailbox = one();
        let other = twin(&mailbox, "f-deleted", "Plan");
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        fixture.act(id, ActionKind::Trash, None).await;
        mailbox.lose_answer_to("MoveItem");
        fixture.broken_off().await;
        if alike {
            mailbox.add_item(other);
        }
        fixture.empty_trash().await;
        assert!(fixture.undo().await);
        fixture.settle().await;
        assert!(mailbox.deletions().is_empty(), "{alike}");
        if alike {
            assert_eq!(mailbox.items_in("f-deleted").len(), 2);
            // Undo and Empty Trash.
            assert_eq!(fixture.failed().await, 2);
        } else {
            assert_eq!(mailbox.items_in("f-inbox").len(), 1);
            assert_eq!(fixture.failed().await, 0);
        }
    }
}

/// The same when the message can't be found as the move itself is tried again,
/// with the Undo behind it.
#[tokio::test]
async fn emptying_trash_ends_when_a_move_tried_again_finds_nothing() {
    let mailbox = one();
    let alike = twin(&mailbox, "f-deleted", "Plan");
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Trash, None).await;
    mailbox.lose_answer_to("MoveItem");
    fixture.broken_off().await;
    mailbox.add_item(alike);
    fixture.empty_trash().await;
    // Undo comes while the move is being tried again.
    fixture.trashing("inflight").await;
    assert!(fixture.undo().await);
    fixture.trashing("pending").await;
    fixture.settle().await;
    assert!(mailbox.deletions().is_empty());
    assert_eq!(mailbox.items_in("f-deleted").len(), 2);
    assert_eq!(fixture.failed().await, 2);
}

/// Only listing both folders again shows where a message is whose move was
/// given up without an answer.
#[tokio::test]
async fn an_undo_given_up_shows_the_message_where_it_is() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    mailbox.hang_up_on("MoveItem");
    fixture.broken_off().await;
    assert!(fixture.undo().await);
    let last = fixture.ctx.db.write(|conn| {
        let sql = "UPDATE pending_actions SET attempts = 7 WHERE state = 'pending'";
        Ok(conn.execute(sql, [])?)
    });
    last.await.unwrap();
    mailbox.hang_up_on("GetItem");
    fixture.broken_off().await;
    assert_eq!(fixture.failed().await, 1);
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [kept("Inbox", "Plan", false, false)]
    );
    assert_eq!(fixture.message_id("m-1").await, Some(id));
}

/// A mark is set to a value, so the opposite goes out in any case.
#[tokio::test]
async fn undo_of_a_mark_reaches_the_server_after_a_lost_answer() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::MarkRead, None).await;
    mailbox.lose_answer_to("UpdateItem");
    fixture.broken_off().await;
    assert!(mailbox.item("m-1").unwrap().is_read);
    assert!(fixture.undo().await);
    fixture.settle().await;
    assert!(!mailbox.item("m-1").unwrap().is_read);
    assert_eq!(
        fixture.messages().await,
        [kept("Inbox", "Plan", false, false)]
    );
}

/// What the server surely never got is only taken back here.
#[tokio::test]
async fn undo_asks_nothing_of_a_server_that_was_never_reached() {
    let mailbox = one();
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    fixture.act(id, ActionKind::Archive, None).await;
    let before = mailbox.operations().len();
    assert!(fixture.undo().await);
    fixture.actions().await;
    assert_eq!(since(&mailbox, before), [""; 0]);
    let error = CoreError::NotConnected(Box::new(CoreError::Network("connect".into())));
    assert!(!crate::queue::may_have_run(&error));
    for refused in [
        CoreError::ExchangeRefused("no".into()),
        CoreError::JmapRefused("no".into()),
        CoreError::NeedsReauth,
    ] {
        assert!(!crate::queue::may_have_run(&refused), "{refused}");
    }
    // A gateway's 502, a timeout and a broken connection.
    assert!(crate::queue::may_have_run(&CoreError::Network(
        "502".into()
    )));
    assert!(crate::queue::may_have_run(&CoreError::Offline));
}

/// The server refuses a move out of Trash, and the one after it is still to
/// go. Emptying Trash waits for that one, and then leaves the message alone.
#[tokio::test]
async fn emptying_trash_waits_for_the_move_after_a_refused_one() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_item(Mail::message("m-1", "f-deleted", "Plan", &ago(1)));
    mailbox.add_item(Mail::message("m-2", "f-deleted", "Old offer", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    let inbox = fixture.folder_id("Inbox").await;
    fixture.act(id, ActionKind::Move, Some(inbox)).await;
    fixture.act(id, ActionKind::Archive, None).await;
    fixture.later("archive").await;
    mailbox.refuse_item("m-1", "ErrorAccessDenied");
    fixture.actions().await;
    assert_eq!(fixture.failed().await, 1);
    fixture.empty_trash().await;
    fixture.actions().await;
    assert_eq!(mailbox.items_in("f-deleted").len(), 2);

    fixture.settle().await;
    fixture.settle().await;
    assert_eq!(fixture.failed().await, 1);
    assert_eq!(mailbox.items_in("f-archive").len(), 1);
    assert!(mailbox.items_in("f-deleted").is_empty());
    assert_eq!(
        fixture.messages().await,
        [kept("Archive", "Plan", false, false)]
    );
}

/// Another device deletes the folder that a message is on its way to. The
/// server still has the message where it was, so it is shown there again with
/// its star, and goes only with that folder.
#[tokio::test]
async fn mail_on_its_way_to_a_folder_that_goes_is_back_where_it_was() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_folder("f-trips", ROOT, "Trips");
    mailbox.add_item(Mail::message("m-1", "f-trips", "Plan", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    let archive = fixture.folder_id("Archive").await;
    fixture.act(id, ActionKind::Move, Some(archive)).await;
    fixture.act(id, ActionKind::Star, None).await;
    fixture.later("move").await;
    mailbox.delete_folder("f-archive");
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [kept("Trips", "Plan", false, true)]
    );
    fixture.settle().await;
    let [item] = &mailbox.items_in("f-trips")[..] else {
        panic!("one item");
    };
    assert!(item.flagged);
    assert_eq!(fixture.message_id("m-1").await, Some(id));

    // Who deletes the folder now sees what is in it.
    fixture.delete_folder("Trips").await;
    assert!(mailbox.items_in("f-trips").is_empty());
    assert!(fixture.messages().await.is_empty());
}

/// The move there got no answer. The server made it, so the message went with
/// the folder, or never got to it.
#[tokio::test]
async fn mail_that_may_have_gone_with_a_folder_is_looked_for() {
    for went in [true, false] {
        let mailbox = one();
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        fixture.act(id, ActionKind::Archive, None).await;
        fixture.act(id, ActionKind::Star, None).await;
        if went {
            mailbox.lose_answer_to("MoveItem");
            fixture.broken_off().await;
        } else {
            let unsure = fixture.ctx.db.write(|conn| {
                let sql = "SELECT id FROM pending_actions WHERE kind = 'archive'";
                let moved = conn.query_row(sql, [], |row| row.get(0))?;
                repo::actions::note_may_have_run(conn, moved)
            });
            unsure.await.unwrap();
        }
        mailbox.delete_folder("f-archive");
        fixture.pass().await;
        fixture.settle().await;
        let there: &[_] = match went {
            true => &[],
            false => &[kept("Inbox", "Plan", false, true)],
        };
        assert_eq!(fixture.messages().await, there, "went: {went}");
    }
}

/// The user deletes the folder that a message is on its way to. The server
/// still has the message where it was, unless it made the move, whose answer
/// never came.
#[tokio::test]
async fn mail_on_its_way_to_a_folder_deleted_here_is_back_where_it_was() {
    for went in [false, true] {
        let mailbox = one();
        mailbox.add_folder("f-trips", ROOT, "Trips");
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        let trips = fixture.folder_id("Trips").await;
        fixture.act(id, ActionKind::Move, Some(trips)).await;
        fixture.act(id, ActionKind::Star, None).await;
        if went {
            mailbox.lose_answer_to("MoveItem");
            fixture.broken_off().await;
        }
        fixture.later("move").await;
        fixture.delete_folder("Trips").await;
        // Shown at once, without a sync.
        assert_eq!(
            fixture.messages().await,
            [kept("Inbox", "Plan", false, true)],
            "went: {went}"
        );
        fixture.settle().await;
        fixture.settle().await;
        let there: &[_] = match went {
            true => &[],
            false => &[kept("Inbox", "Plan", false, true)],
        };
        assert_eq!(fixture.messages().await, there, "went: {went}");
        assert_eq!(mailbox.items_in("f-inbox").len(), there.len());
    }
}

/// The user deletes the folder that a message is on its way to, while the server
/// is asked to make the move, or where the message is after an answer was lost.
/// The move stays taken back whatever the server says, without a word.
#[tokio::test]
async fn a_move_into_a_folder_deleted_as_it_runs_stays_taken_back() {
    for asks_again in [false, true] {
        let mailbox = one();
        mailbox.add_folder("f-trips", ROOT, "Trips");
        let mut fixture = fixture(&mailbox).await;
        let id = fixture.first().await;
        let trips = fixture.folder_id("Trips").await;
        fixture.act(id, ActionKind::Move, Some(trips)).await;
        if asks_again {
            mailbox.hang_up_on("MoveItem");
            fixture.broken_off().await;
            fixture.due_now().await;
        } else {
            mailbox.refuse_item("m-1", "ErrorAccessDenied");
        }
        fixture.events();
        {
            let mut misplaced = false;
            let client = &fixture.session.client;
            let work = run_actions(&fixture.ctx, &fixture.config, client, &mut misplaced);
            let mut work = std::pin::pin!(work);
            fixture.has_one_in_hand(work.as_mut()).await;
            fixture.delete_folder("Trips").await;
            work.await.unwrap();
        }
        assert_eq!(mailbox.requests("MoveItem").len(), 1, "{asks_again}");
        let left = fixture.unfinished().await;
        let left = left.iter().map(|(kind, state, _)| (&**kind, &**state));
        let left = left.collect::<Vec<_>>();
        assert_eq!(left, [("move", "cancelled")], "{asks_again}");
        let told = fixture.events().into_iter().any(|event| match event {
            CoreEvent::ChangeFailed { .. } => true,
            CoreEvent::ActionState { state, .. } => state == "failed",
            _ => false,
        });
        assert!(!told, "{asks_again}");
        assert_eq!(
            fixture.messages().await,
            [kept("Inbox", "Plan", false, false)],
            "{asks_again}"
        );
    }
}

/// Another device deletes the folder that a move is to take a message out of,
/// and the message with it. Undo has nowhere to put it back, and the next sync
/// finds that it is gone.
#[tokio::test]
async fn undo_of_a_move_out_of_a_folder_that_is_gone_leaves_it_to_the_sync() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    mailbox.add_folder("f-trips", ROOT, "Trips");
    mailbox.add_item(Mail::message("m-1", "f-trips", "Plan", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.first().await;
    let archive = fixture.folder_id("Archive").await;
    fixture.act(id, ActionKind::Move, Some(archive)).await;
    fixture.later("move").await;
    mailbox.delete_folder("f-trips");
    fixture.pass().await;
    assert!(fixture.undo().await);
    assert!(fixture.waiting().await.is_empty());
    fixture.pass().await;
    assert!(fixture.messages().await.is_empty());
}
