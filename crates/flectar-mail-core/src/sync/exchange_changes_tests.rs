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

/// Mail that somebody takes out of Deleted Items or Junk Email before the
/// server hears of its deletion stays, and what is still there goes.
#[tokio::test]
async fn mail_taken_out_before_its_deletion_went_out_stays() {
    let mailbox = full(4);
    let mut fixture = fixture(&mailbox).await;
    let ids = fixture.all(4).await;
    let inbox = fixture.folder_id("Inbox").await;
    for (at, id) in ids.iter().enumerate() {
        let away = [ActionKind::Trash, ActionKind::Spam][at / 2];
        fixture.act(*id, away, None).await;
    }
    fixture.actions().await;
    for id in &ids {
        fixture.act(*id, ActionKind::DeletePermanently, None).await;
    }
    fixture.act(ids[1], ActionKind::Move, Some(inbox)).await;
    fixture.act(ids[3], ActionKind::Move, Some(inbox)).await;
    fixture.actions().await;
    assert!(fixture.unfinished().await.is_empty());
    assert!(mailbox.items_in("f-deleted").is_empty());
    assert!(mailbox.items_in("f-junk").is_empty());
    assert_eq!(mailbox.items_in("f-inbox").len(), 2);
    assert_eq!(
        fixture.messages().await,
        [
            kept("Inbox", "Plan 2", false, false),
            kept("Inbox", "Plan 4", false, false)
        ]
    );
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

/// A draft of Outlook's whose copy came while it was being sent, and stands
/// for it since. The send ended without an answer.
async fn draft_that_stands_for_its_copy(mailbox: &Mailbox) -> (Fixture, i64, i64) {
    mailbox.add_item(Mail {
        is_draft: true,
        ..Mail::message("d-1", "f-drafts", "Plans", &ago(1))
    });
    let mut fixture = fixture(mailbox).await;
    fixture.pass().await;
    let draft = fixture.message_id("d-1").await.unwrap();
    let account_id = fixture.config.id;
    mailbox.add_item(in_sent("s-1", "Plans", 0));
    let copy = mailbox.item("s-1").unwrap();
    let original = crate::mail_files::write(
        &fixture.ctx.paths,
        account_id,
        "plans.outgoing.eml",
        copy.mime.as_bytes(),
        "outgoing MIME snapshot",
    );
    let original = original.await.unwrap().to_string_lossy().into_owned();
    fixture.send_draft(draft).await;
    let sending = fixture.ctx.db.write(move |conn| {
        conn.execute(
            "UPDATE messages SET message_id = ?2, raw_path = ?3 WHERE id = ?1",
            rusqlite::params![draft, copy.message_id.trim_matches(['<', '>']), original],
        )?;
        let send = conn.query_row(
            "SELECT id FROM pending_actions WHERE message_id = ?1 AND kind = 'send'",
            [draft],
            |row| row.get(0),
        )?;
        assert!(repo::actions::try_claim(conn, send)?);
        Ok(send)
    });
    let send = sending.await.unwrap();
    fixture.pass().await;
    assert_eq!(fixture.message_id("s-1").await, Some(draft));
    let unanswered = fixture
        .ctx
        .db
        .write(move |conn| repo::actions::fail_uncertain(conn, send, "no reply"));
    unanswered.await.unwrap();
    (fixture, draft, send)
}

/// The copy came while the draft was still being sent, which then stands for
/// it. Outlook's own draft goes all the same.
#[tokio::test]
async fn a_copy_that_comes_during_the_send_takes_outlooks_draft_along() {
    let mailbox = Mailbox::new();
    let (fixture, _, send) = draft_that_stands_for_its_copy(&mailbox).await;
    let ended = crate::queue::arrived::end_sends(&fixture.ctx, fixture.config.id).await;
    assert_eq!(ended, [send]);
    fixture.actions().await;
    assert!(mailbox.items_in("f-drafts").is_empty());
    assert_eq!(mailbox.items_in("f-sent").len(), 1);
}

/// The same, but the draft is open then, and is sent again as it was.
/// Outlook's draft still goes, and both messages stay in Sent Items.
#[tokio::test]
async fn a_draft_sent_again_after_its_copy_came_takes_outlooks_along() {
    let mailbox = Mailbox::new();
    let (fixture, draft, send) = draft_that_stands_for_its_copy(&mailbox).await;
    let staging = fixture.ctx.paths.draft_attachments_dir();
    let open = fixture.ctx.open_drafts.hold(draft, staging);
    let ended = crate::queue::arrived::end_sends(&fixture.ctx, fixture.config.id).await;
    assert!(ended.is_empty());
    let again = fixture.ctx.db.write(move |conn| {
        let payload = serde_json::json!({ "draftId": draft });
        repo::actions::queue_send_again(conn, send, 0, &payload)
    });
    again.await.unwrap();
    drop(open);
    assert_eq!(fixture.sends().await, 1);
    fixture.actions().await;
    assert!(mailbox.items_in("f-drafts").is_empty());
    assert_eq!(mailbox.items_in("f-sent").len(), 2);
}

impl Fixture {
    /// The folder Sent Items as a sync reads it at its start.
    async fn sent_items(&self) -> SyncedFolder {
        let account_id = self.config.id;
        let read = self
            .ctx
            .db
            .read(move |conn| repo::ews::synced_folders(conn, account_id));
        let mut folders = read.await.unwrap().into_iter();
        let sent = folders.find(|folder| folder.role.as_deref() == Some(roles::SENT));
        sent.unwrap()
    }

    /// A sync that read `folder` a while ago gets to it, with no time left.
    async fn goes_on_with(&self, folder: SyncedFolder) -> FolderRead {
        let place = (folder.id, folder.role.clone());
        let places = HashMap::from([(folder.ews_id.clone(), place)]);
        let client = &self.session.client;
        let (ctx, config) = (&self.ctx, &self.config);
        let mut round = Round::default();
        let since = self.live_since;
        let read = sync_items(
            ctx,
            config,
            client,
            &places,
            folder,
            &mut round,
            Start::Ask,
            None,
            since,
            Turn::Sure,
            tokio::time::Instant::now(),
        );
        read.await.unwrap()
    }
}

/// Nothing brings new mail ahead of a listing there, so it goes by pages alone.
#[tokio::test]
async fn a_listing_goes_on_for_all_its_pages_whatever_time_they_take() {
    let mailbox = Mailbox::new();
    mailbox.set_page(1);
    for n in 0..3 * PAGES_PER_PASS {
        mailbox.add_item(in_sent(&format!("s-{n}"), &format!("Sent {n}"), 1));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    assert_eq!(fixture.messages().await.len(), PAGES_PER_PASS);
    let sent = fixture.sent_items().await;
    assert!(fixture.goes_on_with(sent).await.more);
    let here = fixture.messages().await.len();
    assert_eq!(here, 2 * PAGES_PER_PASS, "the listing was cut short");
}

/// The listing of a folder starts over while a sync is at that folder. What
/// the sync has then counts for nothing, and no mail goes.
#[tokio::test]
async fn a_listing_that_starts_over_during_a_sync_goes_first() {
    let mailbox = Mailbox::new();
    for (id, subject) in [("s-1", "One"), ("s-2", "Two"), ("s-3", "Three")] {
        mailbox.add_item(in_sent(id, subject, 1));
    }
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let before = fixture.sent_items().await;
    let folder_id = before.id;
    let list_again = fixture
        .ctx
        .db
        .write(move |conn| repo::ews::list_again(conn, folder_id));
    list_again.await.unwrap();
    mailbox.add_item(in_sent("s-4", "Four", 0));
    let read = fixture.goes_on_with(before).await;
    assert!(read.more && !read.current && !read.changed);
    let now = fixture.sent_items().await;
    assert!(now.listing && now.item_state.is_none());

    // Or just before the listing would end, its last page stored.
    let ending = SyncedFolder {
        item_state: Some("last".into()),
        ..now
    };
    assert!(
        finish_listing(&fixture.ctx, ending)
            .await
            .unwrap()
            .is_none()
    );

    for _ in 0..2 {
        fixture.pass().await;
        let messages = fixture.messages().await;
        let sent = |subject| kept("Sent Items", subject, true, false);
        assert_eq!(messages, ["Four", "One", "Three", "Two"].map(sent));
    }
    assert!(!fixture.sent_items().await.listing);
}

/// Changed before it is sent again, it is another message. Outlook's draft
/// goes with that one, and both that went out are in Sent here too.
#[tokio::test]
async fn a_changed_draft_sent_after_its_copy_came_leaves_that_one() {
    let mailbox = Mailbox::new();
    let (mut fixture, draft, send) = draft_that_stands_for_its_copy(&mailbox).await;
    let again = fixture.ctx.db.write(move |conn| {
        let sql = "UPDATE messages SET subject = 'New plans' WHERE id = ?1";
        conn.execute(sql, [draft])?;
        repo::sent_drafts::renew_if_changed(conn, draft)?;
        let payload = serde_json::json!({ "draftId": draft });
        repo::actions::queue_send_again(conn, send, 0, &payload)
    });
    again.await.unwrap();
    // A sync that has begun by then gets to Sent Items after the send.
    let before = fixture.sent_items().await;
    assert_eq!(fixture.sends().await, 1);
    fixture.actions().await;
    assert!(mailbox.items_in("f-drafts").is_empty());
    assert_eq!(mailbox.items_in("f-sent").len(), 2);
    assert!(fixture.goes_on_with(before).await.more);
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [
            kept("Sent Items", "New plans", true, false),
            kept("Sent Items", "Plans", true, false)
        ]
    );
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

/// A draft in Deleted Items, here after a sync.
async fn draft_in_trash(mailbox: &Mailbox) -> (Fixture, i64) {
    mailbox.add_item(Mail {
        is_draft: true,
        ..Mail::message("d-1", "f-deleted", "Plans", &ago(1))
    });
    let mut fixture = fixture(mailbox).await;
    fixture.pass().await;
    let draft = fixture.message_id("d-1").await.unwrap();
    (fixture, draft)
}

/// Queues the draft's move to Drafts.
async fn to_drafts(fixture: &Fixture, draft: i64) {
    let drafts = fixture.folder_id("Drafts").await;
    fixture.act(draft, ActionKind::Move, Some(drafts)).await;
}

/// Outlook changes a letter of the text, which leaves its size as it was.
fn outlook_edits(mailbox: &Mailbox, id: &str) {
    mailbox.change_item(id, |item| {
        let size = item.size();
        item.mime = item.mime.replace("About Plans", "Above Plans");
        assert_eq!(item.size(), size);
    });
}

fn only_in_drafts(mailbox: &Mailbox) -> Mail {
    let [moved] = <[Mail; 1]>::try_from(mailbox.items_in("f-drafts")).unwrap();
    moved
}

/// A draft goes from Trash back to Drafts as itself, under the id the server
/// gives it there (#1370).
#[tokio::test]
async fn a_draft_leaves_trash_for_drafts() {
    let mailbox = Mailbox::new();
    let (mut fixture, draft) = draft_in_trash(&mailbox).await;
    to_drafts(&fixture, draft).await;
    fixture.actions().await;
    assert!(fixture.unfinished().await.is_empty());
    assert!(mailbox.items_in("f-deleted").is_empty());
    let moved = only_in_drafts(&mailbox);
    assert!(moved.is_draft);
    assert_eq!(fixture.message_id(&moved.id).await, Some(draft));
    assert_eq!(fixture.messages().await.len(), 1);

    // Written on since, it is still that draft once a sync meets it there,
    // and after a star from here.
    fixture.write_draft(draft, "Local").await;
    fixture.pass().await;
    fixture.act(draft, ActionKind::Star, None).await;
    fixture.actions().await;
    fixture.pass().await;
    assert_eq!(
        fixture.messages().await,
        [kept("Drafts", "Local", false, true)]
    );
    assert_eq!(fixture.message_id(&moved.id).await, Some(draft));
    // An edit in Outlook stands beside what was written here.
    outlook_edits(&mailbox, &moved.id);
    fixture.pass().await;
    fixture.has_both_drafts(draft, "Local", "Plans").await;
}

/// Outlook edits only the text, while the move waits here or right after it.
#[tokio::test]
async fn an_edit_around_a_move_is_seen() {
    for waits in [true, false] {
        for written in [true, false] {
            let mailbox = Mailbox::new();
            let (mut fixture, draft) = draft_in_trash(&mailbox).await;
            to_drafts(&fixture, draft).await;
            if waits {
                outlook_edits(&mailbox, "d-1");
            }
            fixture.actions().await;
            let moved = only_in_drafts(&mailbox);
            if !waits {
                outlook_edits(&mailbox, &moved.id);
            }
            if written {
                fixture.write_draft(draft, "Local").await;
            }
            fixture.pass().await;
            if written {
                fixture.has_both_drafts(draft, "Local", "Plans").await;
            } else {
                // Read again as it is now.
                assert_ne!(fixture.message_id(&moved.id).await, Some(draft));
                assert_eq!(fixture.messages().await.len(), 1);
            }
        }
    }
}

/// A draft that an earlier version of the app kept has no version, and goes by
/// its size until a change from here gives it one.
#[tokio::test]
async fn a_draft_without_a_version_gets_one_as_it_moves() {
    let mailbox = Mailbox::new();
    let (mut fixture, draft) = draft_in_trash(&mailbox).await;
    let write = fixture.ctx.db.write(|conn| {
        conn.execute("UPDATE messages SET graph_draft_key = NULL", [])?;
        Ok(())
    });
    write.await.unwrap();
    to_drafts(&fixture, draft).await;
    fixture.actions().await;
    fixture.pass().await;
    let moved = only_in_drafts(&mailbox);
    assert_eq!(fixture.message_id(&moved.id).await, Some(draft));
    fixture.write_draft(draft, "Local").await;
    outlook_edits(&mailbox, &moved.id);
    fixture.pass().await;
    fixture.has_both_drafts(draft, "Local", "Plans").await;
}

/// A sync that finds such a draft unchanged takes the version it has. The
/// next edit is seen then, whatever it does to the size.
#[tokio::test]
async fn a_draft_without_a_version_gets_one_from_a_sync() {
    let mailbox = Mailbox::new();
    let (mut fixture, draft) = draft_in_trash(&mailbox).await;
    let version = "SELECT graph_draft_key FROM messages";
    let forget = fixture.ctx.db.write(|conn| {
        conn.execute("UPDATE messages SET graph_draft_key = NULL", [])?;
        Ok(())
    });
    forget.await.unwrap();
    mailbox.change_item("d-1", |item| item.is_read = !item.is_read);
    fixture.pass().await;
    let known = fixture
        .ctx
        .db
        .read(move |conn| Ok(conn.query_row(version, [], |row| row.get::<_, Option<String>>(0))?));
    assert!(known.await.unwrap().is_some());
    assert_eq!(fixture.message_id("d-1").await, Some(draft));
    outlook_edits(&mailbox, "d-1");
    fixture.pass().await;
    assert_ne!(fixture.message_id("d-1").await, Some(draft));
}

/// Once a draft is sent from here its copy on the server goes, unless it was
/// edited there: that text wasn't sent, and shows here as a draft. Without a
/// version, as an earlier version of the app kept it, the size tells.
#[tokio::test]
async fn the_draft_of_a_sent_message_goes_unless_it_was_edited() {
    for (edited, has_version) in [(false, true), (true, true), (false, false), (true, false)] {
        let mailbox = Mailbox::new();
        let (mut fixture, draft) = draft_in_trash(&mailbox).await;
        to_drafts(&fixture, draft).await;
        fixture.actions().await;
        fixture.pass().await;
        let moved = only_in_drafts(&mailbox);
        if edited && has_version {
            outlook_edits(&mailbox, &moved.id);
        } else if edited {
            mailbox.change_item(&moved.id, |item| {
                item.mime = item.mime.replace("About Plans", "All about Plans");
            });
        }
        // As filing the sent message leaves it.
        let id = moved.id.clone();
        let write = fixture.ctx.db.write(move |conn| {
            let (version, size): (Option<String>, Option<i64>) = conn.query_row(
                "SELECT graph_draft_key, size FROM messages WHERE id = ?1",
                [draft],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert!(version.is_some() && size.is_some());
            let version = version.filter(|_| has_version);
            let payload = serde_json::json!({"ewsId": id, "version": version, "size": size});
            crate::db::repo::messages::delete(conn, draft)?;
            let kind = "delete_permanently";
            crate::db::repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
            Ok(())
        });
        write.await.unwrap();
        // A sync passes over the draft while its deletion waits.
        fixture.pass().await;
        assert!(fixture.messages().await.is_empty());
        fixture.actions().await;
        fixture.pass().await;
        assert!(fixture.unfinished().await.is_empty());
        let left = usize::from(edited);
        assert_eq!(mailbox.items_in("f-drafts").len(), left);
        assert_eq!(fixture.messages().await.len(), left);
    }
}

/// A draft whose send may have gone out can stand for the copy in Sent Items
/// by the time it is sent again. That copy is no draft, and stays.
#[tokio::test]
async fn the_copy_in_sent_items_does_not_go_as_a_draft() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("s-1", "f-sent", "Plans", &ago(1)));
    let mut fixture = fixture(&mailbox).await;
    fixture.pass().await;
    let write = fixture.ctx.db.write(|conn| {
        let payload = serde_json::json!({"ewsId": "s-1", "version": null, "size": null});
        let kind = "delete_permanently";
        crate::db::repo::actions::enqueue(conn, 1, kind, None, None, &payload, None)?;
        Ok(())
    });
    write.await.unwrap();
    fixture.actions().await;
    assert!(fixture.unfinished().await.is_empty());
    assert_eq!(mailbox.items_in("f-sent").len(), 1);

    let draft = fixture.message_id("s-1").await.unwrap();
    let stands_for_it = fixture.ctx.db.write(move |conn| {
        conn.execute("UPDATE messages SET is_draft = 1 WHERE id = ?1", [draft])?;
        Ok(())
    });
    stands_for_it.await.unwrap();
    fixture.send_draft(draft).await;
    assert_eq!(fixture.sends().await, 1);
    fixture.actions().await;
    assert_eq!(mailbox.items_in("f-sent").len(), 2);
    assert_eq!(fixture.message_id("s-1").await, Some(draft));
}

/// A draft goes out while its move to Drafts is under way, or the move comes
/// due while it goes out: it ends in Sent alone, and no draft is left.
#[tokio::test]
async fn a_send_and_the_move_of_its_draft_take_turns() {
    for move_first in [true, false] {
        let mailbox = Mailbox::new();
        let (mut fixture, draft) = draft_in_trash(&mailbox).await;
        to_drafts(&fixture, draft).await;
        fixture.send_beside_the_move(draft, move_first).await;
        assert_eq!(mailbox.sent().len(), 1, "{move_first}");
        for _ in 0..2 {
            for (folder, holds) in [("f-sent", 1), ("f-drafts", 0), ("f-deleted", 0)] {
                let items = mailbox.items_in(folder);
                assert_eq!(items.len(), holds, "{move_first} {folder}");
            }
            let messages = fixture.messages().await;
            assert_eq!(messages, [kept("Sent Items", "Plans", true, false)]);
            fixture.pass().await;
        }
    }
}

/// A move and a star that never went out hold up no send. The server's draft
/// goes from Trash then, and the star goes to the sent message.
#[tokio::test]
async fn a_draft_goes_out_before_changes_that_wait() {
    let mailbox = Mailbox::new();
    let (mut fixture, draft) = draft_in_trash(&mailbox).await;
    fixture.act(draft, ActionKind::Star, None).await;
    to_drafts(&fixture, draft).await;
    fixture.send_draft(draft).await;
    assert_eq!(fixture.sends().await, 1);
    fixture.actions().await;
    assert!(mailbox.requests("MoveItem").is_empty());
    assert!(mailbox.items_in("f-drafts").is_empty());
    assert!(mailbox.items_in("f-deleted").is_empty());
    let [sent] = <[Mail; 1]>::try_from(mailbox.items_in("f-sent")).unwrap();
    assert!(sent.flagged);
    fixture.pass().await;
    let messages = fixture.messages().await;
    assert_eq!(messages, [kept("Sent Items", "Plans", true, true)]);
    let left = fixture.unfinished().await;
    assert!(
        left.iter().all(|(_, state, _)| state == "cancelled"),
        "{left:?}"
    );
}

/// While the server is out of reach the send is tried all the same, so what
/// keeps it is told.
#[tokio::test]
async fn a_send_beside_a_waiting_move_tells_that_the_server_is_away() {
    let mailbox = Mailbox::new();
    let (fixture, draft) = draft_in_trash(&mailbox).await;
    to_drafts(&fixture, draft).await;
    fixture.send_draft(draft).await;
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let config = at_port(&fixture.config, port);
    let away = super::super::Mailbox::open(&fixture.ctx, &config)
        .await
        .unwrap();
    let error = run_actions(&fixture.ctx, &config, &away, &mut false).await;
    assert!(error.unwrap_err().never_connected());
    let error = crate::queue::execute_due_sends(&fixture.ctx, &config).await;
    let error = error.expect_err("the server is away");
    assert!(error.never_connected(), "{error:?}");
    let left = fixture.unfinished().await;
    let send = left.iter().find(|(kind, ..)| kind == "send").unwrap();
    assert_eq!(send.2, Some(error.to_string()));
}

/// The server made a change to a draft written on here, but its answer got
/// lost. The send waits until the next try finds the draft, which goes then.
/// If Outlook edited it meanwhile, it stays, as that text wasn't sent.
#[tokio::test]
async fn a_send_waits_for_a_change_whose_answer_was_lost() {
    for operation in ["MoveItem", "UpdateItem"] {
        for edited in [false, true] {
            let mailbox = Mailbox::new();
            let (mut fixture, draft) = draft_in_trash(&mailbox).await;
            let client = &fixture.session.client;
            fetch_body(
                &fixture.ctx,
                &fixture.config,
                client,
                draft,
                BodyFetch::Open,
            )
            .await
            .unwrap();
            let folder = if operation == "MoveItem" {
                to_drafts(&fixture, draft).await;
                "f-drafts"
            } else {
                fixture.act(draft, ActionKind::Star, None).await;
                "f-deleted"
            };
            fixture.write_draft(draft, "Local").await;
            mailbox.lose_answer_to(operation);
            fixture.actions().await;
            fixture.send_draft(draft).await;
            assert_eq!(fixture.sends().await, 0, "{operation}");
            let [there] = <[Mail; 1]>::try_from(mailbox.items_in(folder)).unwrap();
            if edited {
                outlook_edits(&mailbox, &there.id);
            }
            fixture.try_again().await;
            assert_eq!(fixture.sends().await, 1, "{operation}");
            fixture.actions().await;
            fixture.pass().await;
            assert_eq!(mailbox.sent().len(), 1);
            let left = mailbox.items_in("f-drafts").len() + mailbox.items_in("f-deleted").len();
            assert_eq!(left, usize::from(edited), "{operation} {edited}");
            assert_eq!(fixture.messages().await.len(), 1 + left);
        }
    }
}

/// Outlook replaced a file of the draft meanwhile by another one of the same
/// name and size. That one wasn't sent, so the draft stays.
#[tokio::test]
async fn a_draft_whose_file_was_replaced_stays() {
    for replaced in [false, true] {
        let mailbox = Mailbox::new();
        let mut mail = Mail {
            is_draft: true,
            ..Mail::message("d-1", "f-deleted", "Plans", &ago(1))
        };
        let part = "Content-Type: text/plain; charset=utf-8\r\n\r\nAbout Plans.\r\n";
        assert!(mail.mime.contains(part));
        mail.mime = mail.mime.replace(
            part,
            &format!(
                "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
                 --b\r\n{part}--b\r\nContent-Type: application/octet-stream\r\n\
                 Content-Disposition: attachment; filename=\"plan.bin\"\r\n\r\n\
                 Monday\r\n--b--\r\n"
            ),
        );
        mailbox.add_item(mail);
        let mut fixture = fixture(&mailbox).await;
        fixture.pass().await;
        let draft = fixture.message_id("d-1").await.unwrap();
        fetch_body(
            &fixture.ctx,
            &fixture.config,
            &fixture.session.client,
            draft,
            BodyFetch::Open,
        )
        .await
        .unwrap();
        to_drafts(&fixture, draft).await;
        fixture.write_draft(draft, "Local").await;
        mailbox.lose_answer_to("MoveItem");
        fixture.actions().await;
        if replaced {
            mailbox.change_item(&only_in_drafts(&mailbox).id, |item| {
                item.mime = item.mime.replace("Monday", "Friday");
            });
        }
        fixture.send_draft(draft).await;
        fixture.try_again().await;
        assert_eq!(fixture.sends().await, 1);
        fixture.actions().await;
        assert_eq!(mailbox.sent().len(), 1);
        let left = mailbox.items_in("f-drafts").len();
        assert_eq!(left, usize::from(replaced), "{replaced}");
    }
}

/// A move that the server refuses for good holds up the send of its draft no
/// longer, and the draft goes from where it is.
#[tokio::test]
async fn a_send_goes_out_after_the_move_of_its_draft_failed() {
    let mailbox = Mailbox::new();
    let (fixture, draft) = draft_in_trash(&mailbox).await;
    to_drafts(&fixture, draft).await;
    mailbox.hang_up_on("MoveItem");
    fixture.actions().await;
    fixture.send_draft(draft).await;
    assert_eq!(fixture.sends().await, 0);
    mailbox.refuse_item("d-1", "ErrorMoveCopyFailed");
    fixture.try_again().await;
    assert_eq!(fixture.sends().await, 1);
    fixture.actions().await;
    assert_eq!(mailbox.sent().len(), 1);
    assert!(mailbox.items_in("f-drafts").is_empty());
    assert!(mailbox.items_in("f-deleted").is_empty());
}

/// A send that waited for a move of its draft goes out as soon as the move is
/// over, not with the next look for sends.
#[tokio::test]
async fn the_end_of_a_move_wakes_the_sends() {
    let mailbox = Mailbox::new();
    let (fixture, draft) = draft_in_trash(&mailbox).await;
    let mut events = fixture.ctx.bus.subscribe();
    let mut worker = Worker::start(&fixture).await;
    a_pass(&mut events, true).await;
    while worker.sends.try_recv().is_ok() {}
    to_drafts(&fixture, draft).await;
    mailbox.lose_answer_to("MoveItem");
    fixture.actions().await;
    fixture.send_draft(draft).await;
    assert_eq!(fixture.sends().await, 0);
    fixture.due_later("move", None).await;
    worker.run_actions();
    let woken = tokio::time::timeout(A_LONG_TIME, worker.sends.recv()).await;
    assert_eq!(woken, Ok(Some(())));
    assert_eq!(fixture.sends().await, 1);
    assert_eq!(mailbox.sent().len(), 1);
}

/// The server refuses a move, and the one after it takes the mail from where
/// it is all the same. When it refuses that one too, the mail is shown where
/// it stayed.
#[tokio::test]
async fn a_move_after_a_refused_one_goes_through_or_back_to_the_start() {
    let mailbox = full(2);
    let mut fixture = fixture(&mailbox).await;
    let ids = fixture.all(2).await;
    let archive = fixture.folder_id("Archive").await;
    for id in ids {
        fixture.act(id, ActionKind::Trash, None).await;
        fixture.act(id, ActionKind::Move, Some(archive)).await;
    }
    for id in ["m-1", "m-2", "m-2"] {
        mailbox.refuse_item(id, "ErrorAccessDenied");
    }
    fixture.actions().await;
    let unfinished = fixture.unfinished().await;
    assert_eq!(unfinished.len(), 3, "{unfinished:?}");
    assert!(unfinished.iter().all(|(_, state, _)| state == "failed"));
    let there = |folder| {
        let items = mailbox.items_in(folder).into_iter();
        items.map(|item| item.subject).collect::<Vec<_>>()
    };
    assert_eq!(there("f-archive"), ["Plan 1"]);
    assert_eq!(there("f-inbox"), ["Plan 2"]);
    assert_eq!(
        fixture.messages().await,
        [
            kept("Archive", "Plan 1", false, false),
            kept("Inbox", "Plan 2", false, false)
        ]
    );
}
