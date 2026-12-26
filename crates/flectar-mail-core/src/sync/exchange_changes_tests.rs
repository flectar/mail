//! Many changes that wait at once, and what becomes of each (#1335).

use super::*;
use crate::events::ChangeFailure;

/// A mailbox with `count` messages in its Inbox, from `m-1` on.
fn full(count: usize) -> Mailbox {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    for at in 1..=count {
        let (id, subject) = (format!("m-{at}"), format!("Plan {at}"));
        mailbox.add_item(Mail::message(&id, "f-inbox", &subject, &ago(1)));
    }
    mailbox
}

impl Fixture {
    /// Reads the mailbox, and returns the rows of the messages `m-1` on.
    async fn all(&mut self, count: usize) -> Vec<i64> {
        self.pass().await;
        let mut ids = Vec::with_capacity(count);
        for at in 1..=count {
            ids.push(self.message_id(&format!("m-{at}")).await.unwrap());
        }
        ids
    }

    /// Lets the waiting actions of `kind` go out only from `at` on.
    async fn due_later(&self, kind: &'static str, at: Option<i64>) {
        let write = self.ctx.db.write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET not_before = ?2 WHERE kind = ?1 AND state = 'pending'",
                rusqlite::params![kind, at],
            )?;
            Ok(())
        });
        write.await.unwrap();
    }
}

#[tokio::test]
async fn a_request_changes_a_hundred_messages() {
    let mailbox = full(105);
    let mut fixture = fixture(&mailbox).await;
    let ids = fixture.all(105).await;
    for (at, id) in ids.iter().enumerate() {
        fixture.act(*id, ActionKind::MarkRead, None).await;
        if at < 3 {
            fixture.act(*id, ActionKind::Star, None).await;
        }
        fixture.act(*id, ActionKind::Archive, None).await;
    }
    let before = mailbox.operations().len();
    fixture.actions().await;
    assert_eq!(
        since(&mailbox, before),
        ["UpdateItem", "UpdateItem", "MoveItem", "MoveItem"]
    );
    assert!(fixture.unfinished().await.is_empty());
    let moved = mailbox.items_in("f-archive");
    assert_eq!(moved.len(), 105);
    assert!(moved.iter().all(|item| item.is_read));
    assert_eq!(moved.iter().filter(|item| item.flagged).count(), 3);
    for item in moved {
        let id = fixture.message_id(&item.id).await;
        assert!(id.is_some_and(|id| ids.contains(&id)));
    }
}

#[tokio::test]
async fn a_message_that_cannot_change_holds_up_no_other() {
    let mailbox = full(4);
    let mut fixture = fixture(&mailbox).await;
    for id in fixture.all(4).await {
        fixture.act(id, ActionKind::Archive, None).await;
    }
    mailbox.refuse_item("m-2", "ErrorAccessDenied");
    // Another device was faster.
    mailbox.delete_item("m-3");
    fixture.actions().await;
    assert_eq!(mailbox.requests("MoveItem").len(), 1);
    assert_eq!(
        fixture.messages().await,
        [
            kept("Archive", "Plan 1", false, false),
            kept("Archive", "Plan 4", false, false),
            kept("Inbox", "Plan 2", false, false)
        ]
    );
    let unfinished = fixture.unfinished().await;
    let [(kind, state, _)] = unfinished.as_slice() else {
        panic!("{unfinished:?}");
    };
    assert_eq!((kind.as_str(), state.as_str()), ("archive", "failed"));
}

/// Whatever changes mail tells once it failed for good, and why (#1407).
#[tokio::test]
async fn a_change_that_failed_for_good_says_so() {
    let mailbox = full(2);
    let mut fixture = fixture(&mailbox).await;
    let ids = fixture.all(2).await;
    let mut events = fixture.ctx.bus.subscribe();
    let mut failures = || {
        let mut failures = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let CoreEvent::ChangeFailed { action_id, why } = event {
                failures.push((action_id, why));
            }
        }
        failures
    };
    for kind in [
        ActionKind::MarkRead,
        ActionKind::Star,
        ActionKind::Archive,
        ActionKind::Trash,
    ] {
        mailbox.refuse_item("m-1", "ErrorAccessDenied");
        fixture.act(ids[0], kind, None).await;
        fixture.act(ids[1], kind, None).await;
        fixture.actions().await;
        let failures = failures();
        assert_eq!(failures.len(), 1, "{kind:?}: {failures:?}");
        // This server gives only a code, which isn't for the user to read.
        assert_eq!(failures[0].1, ChangeFailure::Unsaid, "{kind:?}");
    }

    // Sends and drafts have their own way to tell.
    fixture.act(ids[1], ActionKind::MarkUnread, None).await;
    let account_id = fixture.config.id;
    let due = fixture
        .ctx
        .db
        .read(move |conn| repo::actions::due_except_send(conn, account_id, i64::MAX, 1));
    let action = due.await.unwrap().remove(0);
    for (kind, tells) in [
        ("move", true),
        ("spam", true),
        ("copy", true),
        ("add_label", true),
        ("remove_label", true),
        ("mark_folder_read", true),
        ("delete_permanently", true),
        ("empty_trash", true),
        ("send", false),
        ("save_draft", false),
        ("append_sent", false),
    ] {
        let action = repo::actions::PendingAction {
            kind: kind.into(),
            ..action.clone()
        };
        crate::queue::fail_action(&fixture.ctx, &action, &crate::error::CoreError::Offline)
            .await
            .unwrap();
        let told = if tells {
            vec![(action.id, ChangeFailure::Unanswered)]
        } else {
            Vec::new()
        };
        assert_eq!(failures(), told, "{kind}");
    }
}

/// What the app does by itself, as it marks a message read that was opened,
/// fails without a word (#1407).
#[tokio::test]
async fn a_change_that_nobody_asked_for_fails_quietly() {
    let mailbox = full(1);
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.all(1).await[0];
    mailbox.refuse_item("m-1", "ErrorAccessDenied");
    let mut events = fixture.ctx.bus.subscribe();
    let thread_id = fixture.thread_of(id).await;
    let write = fixture.ctx.db.write(move |conn| {
        let tx = conn.transaction()?;
        let kind = ActionKind::MarkRead;
        let change = crate::apply_thread_action_in(&tx, thread_id, Some(&[id]), kind, None)?;
        repo::actions::note_automatic(&tx, &change.ids())?;
        tx.commit()?;
        Ok(change.ids())
    });
    assert_eq!(write.await.unwrap().len(), 1);
    fixture.actions().await;
    let last = fixture.unfinished().await.pop().unwrap();
    assert_eq!((last.0.as_str(), last.1.as_str()), ("mark_read", "failed"));
    while let Ok(event) = events.try_recv() {
        assert!(
            !matches!(event, CoreEvent::ChangeFailed { .. }),
            "{event:?}"
        );
    }
}

/// Exchange tells only of what changed there, so a mark that it refused is
/// taken away here (#1407).
#[tokio::test]
async fn a_refused_mark_is_taken_back() {
    let mailbox = full(1);
    let mut fixture = fixture(&mailbox).await;
    let id = fixture.all(1).await[0];
    let before = [kept("Inbox", "Plan 1", false, false)];
    mailbox.refuse_item("m-1", "ErrorAccessDenied");
    fixture.act(id, ActionKind::MarkRead, None).await;
    fixture.act(id, ActionKind::Star, None).await;
    assert_ne!(fixture.messages().await, before);
    fixture.actions().await;
    assert_eq!(fixture.messages().await, before);

    // One that fails leaves what the user asked for since. That one knows
    // what the server has all the same, should it fail too.
    fixture.act(id, ActionKind::MarkRead, None).await;
    fixture.act(id, ActionKind::MarkUnread, None).await;
    fixture.due_later("mark_unread", Some(i64::MAX)).await;
    mailbox.refuse_item("m-1", "ErrorAccessDenied");
    fixture.actions().await;
    assert_eq!(fixture.messages().await, before);
    fixture.due_later("mark_unread", None).await;
    mailbox.refuse_item("m-1", "ErrorAccessDenied");
    fixture.actions().await;
    assert_eq!(fixture.messages().await, before);
    let states = fixture.unfinished().await;
    let states: Vec<_> = states.iter().map(|(_, state, _)| state.as_str()).collect();
    assert_eq!(states, ["failed"; 4]);
}

#[tokio::test]
async fn messages_that_the_server_did_not_get_to_go_out_again() {
    let mailbox = full(3);
    let mut fixture = fixture(&mailbox).await;
    for id in fixture.all(3).await {
        fixture.act(id, ActionKind::MarkRead, None).await;
    }
    mailbox.stop_at("m-2", "ErrorMailboxStoreUnavailable");
    fixture.actions().await;
    let read = |id| mailbox.item(id).unwrap().is_read;
    assert_eq!(["m-1", "m-2", "m-3"].map(read), [true, false, true]);
    assert_eq!(mailbox.requests("UpdateItem").len(), 2);
    assert_eq!(fixture.waiting().await.len(), 1);
    fixture.try_again().await;
    assert!(read("m-2"));
    assert!(fixture.unfinished().await.is_empty());
}

#[tokio::test]
async fn a_request_that_failed_goes_out_again_in_smaller_ones() {
    let mailbox = full(30);
    let mut fixture = fixture(&mailbox).await;
    for id in fixture.all(30).await {
        fixture.act(id, ActionKind::MarkRead, None).await;
    }
    mailbox.refuse("UpdateItem", "ErrorBatchProcessingStopped");
    fixture.actions().await;
    assert_eq!(mailbox.requests("UpdateItem").len(), 1);
    let waiting = fixture.waiting().await;
    assert_eq!(waiting.len(), 30);
    // They come due together.
    assert!(waiting.iter().all(|it| *it == (1, waiting[0].1)));
    assert!(waiting[0].1 > now_ms());
    fixture.try_again().await;
    let requests = mailbox.requests("UpdateItem");
    let sizes = requests
        .iter()
        .map(|it| it.matches("<t:ItemChange>").count());
    assert_eq!(sizes.collect::<Vec<_>>(), [30, 25, 5]);
    assert!(fixture.unfinished().await.is_empty());
}

#[tokio::test]
async fn mail_sent_here_is_found_in_sent_items_before_it_changes() {
    let mailbox = Mailbox::new();
    mailbox.add_folder("f-archive", ROOT, "Archive");
    for id in ["s-1", "s-2"] {
        mailbox.add_item(Mail::message(id, "f-sent", id, &ago(1)));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let first = fixture.message_id("s-1").await.unwrap();
    let second = fixture.message_id("s-2").await.unwrap();
    // Neither copy was met yet, and the server hasn't filed the second one.
    let unmet = fixture.ctx.db.write(|conn| {
        conn.execute("UPDATE messages SET ews_id = NULL, is_outgoing = 1", [])?;
        Ok(())
    });
    unmet.await.unwrap();
    mailbox.delete_item("s-2");
    let archive = fixture.folder_id("Archive").await;
    fixture.act(first, ActionKind::Star, None).await;
    fixture.act(first, ActionKind::Move, Some(archive)).await;
    fixture.act(second, ActionKind::Star, None).await;
    let before = mailbox.operations().len();
    fixture.actions().await;
    assert_eq!(
        since(&mailbox, before),
        ["FindItem", "FindItem", "UpdateItem", "MoveItem"]
    );
    let [moved] = <[Mail; 1]>::try_from(mailbox.items_in("f-archive")).unwrap();
    assert!(moved.flagged);
    assert_eq!(fixture.message_id(&moved.id).await, Some(first));
    let waiting = fixture.waiting().await;
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].0, 1);
}

/// A message as Outlook files it in Sent Items, which is read there.
fn in_sent(id: &str, subject: &str, days: i64) -> Mail {
    Mail {
        is_read: true,
        ..Mail::message(id, "f-sent", subject, &ago(days))
    }
}

/// The server filed a message in Sent Items whose send ended without an
/// answer. Its draft goes, with the copy Outlook keeps of it, and the send
/// ends (#1621).
#[tokio::test]
async fn a_copy_in_sent_items_ends_a_send_that_may_be_out() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail {
        is_draft: true,
        ..Mail::message("d-1", "f-drafts", "Plans", &ago(1))
    });
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let draft = fixture.message_id("d-1").await.unwrap();
    let account_id = fixture.config.id;
    mailbox.add_item(in_sent("s-1", "Plans", 0));
    let copy_id = mailbox.item("s-1").unwrap().message_id;
    let sent = fixture.ctx.db.write(move |conn| {
        conn.execute(
            "UPDATE messages SET message_id = ?2 WHERE id = ?1",
            rusqlite::params![draft, copy_id.trim_matches(['<', '>'])],
        )?;
        let payload = serde_json::json!({ "draftId": draft });
        let send =
            repo::actions::enqueue(conn, account_id, "send", Some(draft), None, &payload, None)?;
        repo::sent_drafts::note_started(conn, send)?;
        repo::actions::fail_uncertain(conn, send, "no reply")?;
        Ok(send)
    });
    let send = sent.await.unwrap();
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [kept("Sent Items", "Plans", true, false)]
    );
    let state = fixture
        .ctx
        .db
        .read(move |conn| repo::actions::get(conn, send));
    assert_eq!(state.await.unwrap().unwrap().state, "done");
    fixture.actions().await;
    assert!(mailbox.items_in("f-drafts").is_empty());
}

#[tokio::test]
async fn emptying_trash_keeps_its_place_among_the_changes() {
    let mailbox = full(2);
    let mut fixture = fixture(&mailbox).await;
    let ids = fixture.all(2).await;
    let trash = fixture.folder_id("Deleted Items").await;
    fixture.act(ids[0], ActionKind::Trash, None).await;
    let account_id = fixture.config.id;
    let queued = fixture.ctx.db.write(move |conn| {
        let of = serde_json::json!({ "folderId": trash });
        repo::actions::enqueue(conn, account_id, "empty_trash", None, None, &of, None)
    });
    queued.await.unwrap();
    fixture.act(ids[1], ActionKind::Trash, None).await;
    let before = mailbox.operations().len();
    fixture.actions().await;
    assert_eq!(
        since(&mailbox, before),
        ["MoveItem", "EmptyFolder", "MoveItem"]
    );
    let left = mailbox.items_in("f-deleted");
    let left = left.iter().map(|item| item.subject.as_str());
    assert_eq!(left.collect::<Vec<_>>(), ["Plan 2"]);
    assert!(fixture.unfinished().await.is_empty());
}

/// Outlook deletes drafts that were written on here. They stay as drafts of
/// this device alone, but what was thrown away goes.
#[tokio::test]
async fn a_draft_written_on_here_outlives_its_copy() {
    let mailbox = Mailbox::new();
    for (id, folder) in [("d-1", "f-drafts"), ("d-2", "f-deleted")] {
        mailbox.add_item(Mail {
            is_draft: true,
            ..Mail::message(id, folder, "Plans", &ago(1))
        });
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let draft = fixture.message_id("d-1").await.unwrap();
    let thrown_away = fixture.message_id("d-2").await.unwrap();
    fixture.write_draft(draft, "Local").await;
    fixture.write_draft(thrown_away, "Local").await;
    // Its own subject here isn't a change on the server.
    fixture.pass().await;
    assert_eq!(fixture.message_id("d-1").await, Some(draft));
    mailbox.delete_item("d-1");
    mailbox.delete_item("d-2");
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [kept("Drafts", "Local", false, false)]
    );
    assert_eq!(fixture.message_id("d-1").await, None);
}

/// What a server said of a change reaches the user in its own words, whether
/// it turned the change down or stayed in trouble until the last try. Only a
/// server that said nothing didn't answer (#1602).
#[tokio::test]
async fn the_words_of_the_server_on_a_failed_change_are_told() {
    let said = |words: &str| ChangeFailure::Said(words.into());
    let refusals = [
        (
            "ErrorQuotaExceeded: The mailbox is full.",
            said("The mailbox is full."),
        ),
        ("ErrorAccessDenied", ChangeFailure::Unsaid),
        (
            "ErrorMailboxStoreUnavailable: The mailbox database is offline.",
            said("The mailbox database is offline."),
        ),
        ("ErrorConnectionFailed", ChangeFailure::Unsaid),
    ];
    let mailbox = full(refusals.len() + 2);
    let mut fixture = fixture(&mailbox).await;
    let ids = fixture.all(refusals.len() + 2).await;
    let mut events = fixture.ctx.bus.subscribe();
    let mut told = async |id| {
        fixture.act(id, ActionKind::Star, None).await;
        // It has failed all but once.
        let tried = fixture.ctx.db.write(|conn| {
            let sql = "UPDATE pending_actions SET attempts = ?1 WHERE state = 'pending'";
            Ok(conn.execute(sql, [crate::queue::MAX_ATTEMPTS - 1])?)
        });
        assert_eq!(tried.await.unwrap(), 1);
        fixture.actions().await;
        let mut told = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let CoreEvent::ChangeFailed { why, .. } = event {
                told.push(why);
            }
        }
        told
    };
    for (at, (refusal, why)) in refusals.into_iter().enumerate() {
        mailbox.refuse_item(&format!("m-{}", at + 1), refusal);
        assert_eq!(told(ids[at]).await, [why], "{refusal}");
    }
    mailbox.go_away_for(&["UpdateItem"]);
    assert_eq!(told(ids[4]).await, [ChangeFailure::Unsaid]);
    mailbox.go_away_for(&[]);
    mailbox.hang_up_on("UpdateItem");
    assert_eq!(told(ids[5]).await, [ChangeFailure::Unanswered]);
}
