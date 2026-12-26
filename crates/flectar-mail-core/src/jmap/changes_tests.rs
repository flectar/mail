//! Changes of many messages at once, which go out in as few requests as they
//! come to (RFC 8620 section 5.3).

use super::filing_tests::{ARCHIVE, INBOX, PROJECT, TRASH, act, filed, here, run_due, there};
use super::*;

const NOWHERE: (Option<&str>, Option<&str>) = (None, None);

/// `count` messages, each in the mailbox `mailbox`.
async fn many(
    server: MockJmap,
    count: usize,
    mailbox: &str,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, Vec<String>) {
    let ids: Vec<_> = (0..count).map(|index| format!("E{index}")).collect();
    let mailboxes = [mailbox];
    let mail: Vec<_> = ids.iter().map(|id| (id.as_str(), &mailboxes[..])).collect();
    let (dir, ctx, config, mock) = filed(server, &mail).await;
    (dir, ctx, config, mock, ids)
}

/// How many Emails each Email/set changed or destroyed.
fn sizes(mock: &Mock, change: &str) -> Vec<usize> {
    let calls = mock.calls("Email/set").into_iter();
    let sizes = calls.filter_map(|call| match &call[change] {
        Value::Object(update) => Some(update.len()),
        Value::Array(destroy) if !destroy.is_empty() => Some(destroy.len()),
        _ => None,
    });
    sizes.collect()
}

/// The queue's states with how many actions are in each.
async fn states(ctx: &SyncCtx) -> Vec<(String, i64)> {
    ctx.db
        .read(|conn| {
            let states = "SELECT state, COUNT(*) FROM pending_actions GROUP BY 1 ORDER BY 1";
            let states = conn
                .prepare(states)?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            Ok(states)
        })
        .await
        .unwrap()
}

/// Have all that waits for its next try go out again now.
async fn retry_now(ctx: &SyncCtx) {
    let now = "UPDATE pending_actions SET not_before = 0 WHERE state = 'pending'";
    let waiting = ctx.db.write(move |conn| Ok(conn.execute(now, [])?));
    waiting.await.unwrap();
}

/// Queue marking the whole Inbox read.
async fn mark_inbox_read(ctx: &SyncCtx) {
    let queued = ctx.db.write(|conn| {
        let inbox = repo::folders::by_role(conn, 1, roles::INBOX)?.unwrap();
        let payload = json!({"folderId": inbox.id, "before": now_ms()});
        conn.execute("UPDATE messages SET is_read = 1", [])?;
        repo::actions::enqueue(conn, 1, "mark_folder_read", None, None, &payload, None)
    });
    queued.await.unwrap();
}

/// The server takes 10 at a time, so 25 messages go out in three requests,
/// however much was done to each.
#[tokio::test]
async fn changes_of_many_messages_go_out_together() {
    let (_dir, ctx, config, mock, ids) = many(MockJmap::default(), 25, INBOX).await;
    for kind in [ActionKind::MarkRead, ActionKind::Star, ActionKind::Archive] {
        for id in &ids {
            act(&ctx, id, kind, NOWHERE).await;
        }
    }
    let requests = mock.calls("request").len();
    run_due(&ctx, &config, &mock).await;
    assert_eq!(mock.calls("request").len() - requests, 3);
    // Each has the keywords of its messages, and then their mailboxes.
    assert_eq!(sizes(&mock, "update"), [10, 10, 10, 10, 5, 5]);
    assert_eq!(states(&ctx).await, [("done".to_owned(), 75)]);
    for id in &ids {
        assert_eq!(
            mock.places.lock().unwrap()[id],
            json!({
                "mailboxIds": {ARCHIVE: true}, "keywords": {"$seen": true, "$flagged": true}
            }),
            "{id}"
        );
        assert_eq!(here(&ctx, id).await, [ARCHIVE], "{id}");
    }

    // Two requests a part: where the mail is, and its deletion.
    for id in &ids {
        act(&ctx, id, ActionKind::Trash, NOWHERE).await;
    }
    run_due(&ctx, &config, &mock).await;
    for id in &ids {
        act(&ctx, id, ActionKind::DeletePermanently, NOWHERE).await;
    }
    let requests = mock.calls("request").len();
    run_due(&ctx, &config, &mock).await;
    assert_eq!(mock.calls("request").len() - requests, 6);
    assert_eq!(sizes(&mock, "destroy"), [10, 10, 5]);
    assert_eq!(states(&ctx).await, [("done".to_owned(), 125)]);
    for id in &ids {
        assert!(there(&mock, id).is_empty(), "{id}, on the server");
        assert!(here(&ctx, id).await.is_empty(), "{id}");
    }
    mock.task.abort();
}

/// The last change to a message counts, in the one request that has them all.
#[tokio::test]
async fn changes_of_one_message_come_to_one() {
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &[("E1", &[INBOX])]).await;
    let to_project = (Some(PROJECT), None);
    for (kind, folders) in [
        (ActionKind::Star, NOWHERE),
        (ActionKind::MarkRead, NOWHERE),
        (ActionKind::Unstar, NOWHERE),
        (ActionKind::Archive, NOWHERE),
        (ActionKind::Move, to_project),
    ] {
        act(&ctx, "E1", kind, folders).await;
    }
    run_due(&ctx, &config, &mock).await;
    let updates = mock.calls("Email/set");
    let updates: Vec<_> = updates.iter().map(|call| &call["update"]["E1"]).collect();
    assert_eq!(
        updates,
        [
            &json!({"keywords/$flagged": null, "keywords/$seen": true}),
            &json!({
                "mailboxIds/project-remote": true, "mailboxIds/inbox-remote": null,
                "mailboxIds/archive-remote": null, "mailboxIds/trash-remote": null,
                "mailboxIds/spam-remote": null
            }),
        ]
    );
    assert_eq!(there(&mock, "E1"), [PROJECT]);
    assert_eq!(here(&ctx, "E1").await, [PROJECT]);
    mock.task.abort();
}

/// Mail the server doesn't let the user change holds no other mail back.
#[tokio::test]
async fn mail_that_is_refused_holds_no_other_back() {
    const LOCKED: &str = "locked-remote";
    let mut locked = mailbox(LOCKED, "Locked", None);
    locked["myRights"]["mayRemoveItems"] = json!(false);
    let server = MockJmap {
        mailboxes: vec![locked],
        ..MockJmap::default()
    };
    let mail: [(&str, &[&str]); 4] = [
        ("first", &[TRASH]),
        ("locked", &[TRASH, LOCKED]),
        ("last", &[TRASH]),
        ("kept", &[TRASH, PROJECT]),
    ];
    let (_dir, ctx, config, mock) = filed(server, &mail).await;
    // The server took the right away since this device read it.
    ctx.db
        .write(|conn| Ok(conn.execute("UPDATE folders SET can_remove_mail = 1", [])?))
        .await
        .unwrap();
    let mut moves = Vec::new();
    for (id, _) in mail {
        let on = (
            Some(ARCHIVE),
            Some(if id == "locked" { LOCKED } else { TRASH }),
        );
        moves.push(act(&ctx, id, ActionKind::Move, on).await);
    }
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    // The one that is refused goes again by itself.
    assert_eq!(sizes(&mock, "update"), [4, 1]);
    for ((id, before), moved) in mail.into_iter().zip(moves) {
        let mut after = match id {
            "locked" => before.to_vec(),
            "kept" => vec![ARCHIVE, PROJECT],
            _ => vec![ARCHIVE],
        };
        after.sort();
        let state = if id == "locked" { "pending" } else { "done" };
        assert_eq!(action(&ctx, moved).await.0, state, "{id}");
        assert_eq!(there(&mock, id), after, "{id}");
    }
    mock.task.abort();
}

/// A label the server refuses takes no star or read mark with it (#1514).
/// What was refused goes again in parts, all in one more request, and the
/// other mail doesn't. Where the server may mean another message, each label
/// goes by itself in a third.
#[tokio::test]
async fn a_refused_label_leaves_the_star_and_the_read_mark() {
    for (error, one_by_one) in [
        ("tooManyKeywords", &[][..]),
        ("invalidProperties", &[]),
        ("forbidden", &[1, 1, 1]),
    ] {
        let server = MockJmap {
            refuse_keyword: Some(("work", error)),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock, ids) = many(server, 6, INBOX).await;
        ctx.db
            .write(|conn| {
                Ok(conn.execute(
                    "INSERT INTO labels (id, name, keyword, scope, owner_account_id)
                     VALUES (9, 'Work', 'work', 'account', 1)",
                    [],
                )?)
            })
            .await
            .unwrap();
        // The last three get no label.
        let mut labels = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            act(&ctx, id, ActionKind::Star, NOWHERE).await;
            if index < 3 {
                labels.push(label(&ctx, id).await);
            }
            act(&ctx, id, ActionKind::MarkRead, NOWHERE).await;
        }
        let requests = mock.calls("request").len();
        run_due(&ctx, &config, &mock).await;
        let asked = 2 + usize::from(!one_by_one.is_empty());
        assert_eq!(mock.calls("request").len(), requests + asked, "{error}");
        // The stars, the labels and the read marks of the three.
        let expected = [&[6, 3, 3, 3][..], one_by_one].concat();
        assert_eq!(sizes(&mock, "update"), expected, "{error}");
        let waiting = [("done".to_owned(), 12), ("pending".to_owned(), 3)];
        assert_eq!(states(&ctx).await, waiting, "{error}");
        let marked = json!({"$flagged": true, "$seen": true});
        for id in &ids {
            assert_eq!(keywords_there(&mock, id), marked, "{error} {id}");
        }

        // Tried as often as anything the server refuses, only the label is
        // taken back.
        for _ in 0..crate::queue::MAX_ATTEMPTS {
            retry_now(&ctx).await;
            run_due(&ctx, &config, &mock).await;
        }
        for label in labels {
            assert_eq!(action(&ctx, label).await.0, "failed", "{error}");
        }
        let here = ctx.db.read(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT COUNT(*) FROM messages WHERE is_starred AND is_read),
                        (SELECT COUNT(*) FROM message_labels)",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        });
        assert_eq!(here.await.unwrap(), (6, 0), "{error}");
        mock.task.abort();
    }
}

/// Give Email `id` the label with the id 9. Returns the action.
async fn label(ctx: &SyncCtx, id: &str) -> i64 {
    let id = id.to_owned();
    ctx.db
        .write(move |conn| {
            let message = repo::messages::by_jmap_id(conn, 1, &id)?.unwrap();
            let params = ActionParams {
                label_id: Some(9),
                ..Default::default()
            };
            let thread = message.thread_id.unwrap();
            let only = [message.id];
            let kind = ActionKind::AddLabel;
            crate::apply_thread_action(conn, thread, Some(&only), kind, Some(&params))?;
            Ok(conn.query_row("SELECT MAX(id) FROM pending_actions", [], |row| row.get(0))?)
        })
        .await
        .unwrap()
}

/// The keywords of Email `id` on the server.
fn keywords_there(mock: &Mock, id: &str) -> Value {
    mock.places.lock().unwrap()[id]["keywords"].clone()
}

/// When the answer to a request is lost, as when it took the server too long,
/// what was in it goes again in smaller parts.
#[tokio::test]
async fn what_failed_together_goes_again_in_smaller_parts() {
    let trouble = Arc::<std::sync::Mutex<Option<Trouble>>>::default();
    let server = MockJmap {
        trouble: trouble.clone(),
        ..MockJmap::default()
    };
    let (_dir, ctx, config, mock, ids) = many(server, 10, INBOX).await;
    for id in &ids {
        act(&ctx, id, ActionKind::Archive, NOWHERE).await;
    }
    *trouble.lock().unwrap() = Some(Trouble::AnswerLost);
    run_due(&ctx, &config, &mock).await;
    assert_eq!(states(&ctx).await, [("pending".to_owned(), 10)]);
    retry_now(&ctx).await;
    run_due(&ctx, &config, &mock).await;
    *trouble.lock().unwrap() = None;
    for id in &ids {
        act(&ctx, id, ActionKind::Star, NOWHERE).await;
    }
    retry_now(&ctx).await;
    run_due(&ctx, &config, &mock).await;
    let sizes = sizes(&mock, "update");
    assert_eq!(sizes[..6], [10, 2, 2, 2, 2, 2]);
    // One by one now, each with its star.
    assert_eq!(sizes[6..], [1; 20]);
    assert_eq!(states(&ctx).await, [("done".to_owned(), 20)]);
    for id in &ids {
        assert_eq!(there(&mock, id), [ARCHIVE], "{id}");
    }
    mock.task.abort();
}

/// When another device changes a message at that moment, Stalwart refuses all
/// that is in the call. So each goes again at once in a call of its own, all of
/// them in one request.
#[tokio::test]
async fn mail_refused_along_with_other_mail_goes_again() {
    // A deletion that goes through leaves the mail in another state than the
    // next ones ask for, so these wait for the next try.
    for (kind, mailbox, change, waiting, after) in [
        (ActionKind::Archive, INBOX, "update", 0, &[ARCHIVE][..]),
        (ActionKind::DeletePermanently, TRASH, "destroy", 3, &[][..]),
    ] {
        let trouble = Arc::<std::sync::Mutex<Option<Trouble>>>::default();
        let server = MockJmap {
            trouble: trouble.clone(),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock, ids) = many(server, 4, mailbox).await;
        for id in &ids {
            act(&ctx, id, kind, NOWHERE).await;
        }
        *trouble.lock().unwrap() = Some(Trouble::Conflict);
        run_due(&ctx, &config, &mock).await;
        assert_eq!(sizes(&mock, change), [4, 1, 1, 1, 1], "{kind:?}");
        let mut expected = vec![("done".to_owned(), 4 - waiting)];
        expected.extend((waiting > 0).then(|| ("pending".to_owned(), waiting)));
        assert_eq!(states(&ctx).await, expected, "{kind:?}");
        *trouble.lock().unwrap() = None;
        retry_now(&ctx).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(states(&ctx).await, [("done".to_owned(), 4)], "{kind:?}");
        for id in &ids {
            assert_eq!(there(&mock, id), after, "{kind:?} of {id}, on the server");
            assert_eq!(here(&ctx, id).await, after, "{kind:?} of {id}");
        }
        mock.task.abort();
    }
}

/// Ten messages that the server refuses to change are back as soon as one is:
/// with the second try, after a few seconds (#1601).
#[tokio::test]
async fn mail_refused_together_is_back_with_the_second_try() {
    for (kind, mailbox) in [
        (ActionKind::Archive, INBOX),
        (ActionKind::Star, INBOX),
        (ActionKind::DeletePermanently, TRASH),
    ] {
        let server = MockJmap {
            trouble: Arc::new(std::sync::Mutex::new(Some(Trouble::Refused))),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock, ids) = many(server, 10, mailbox).await;
        let places = mock.places.lock().unwrap().clone();
        for id in &ids {
            act(&ctx, id, kind, NOWHERE).await;
        }
        let requests = mock.calls("request").len();
        run_due(&ctx, &config, &mock).await;
        // A deletion asks where the mail is before each.
        let asks = if mailbox == TRASH { 4 } else { 2 };
        assert_eq!(mock.calls("request").len(), requests + asks, "{kind:?}");
        assert_eq!(states(&ctx).await, [("pending".to_owned(), 10)], "{kind:?}");
        let wait = ctx.db.read(|conn| {
            let last = "SELECT MAX(not_before) FROM pending_actions";
            Ok(conn.query_row(last, [], |row| row.get::<_, i64>(0))? - now_ms())
        });
        assert!(wait.await.unwrap() <= 5_000, "{kind:?}");

        retry_now(&ctx).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(states(&ctx).await, [("failed".to_owned(), 10)], "{kind:?}");
        assert_eq!(*mock.places.lock().unwrap(), places, "{kind:?}");
        for id in &ids {
            assert_eq!(here(&ctx, id).await, [mailbox], "{kind:?} of {id}");
        }
        let starred = "SELECT COUNT(*) FROM messages WHERE is_starred";
        let starred = ctx
            .db
            .read(move |conn| Ok(conn.query_row(starred, [], |row| row.get::<_, i64>(0))?));
        assert_eq!(starred.await.unwrap(), 0, "{kind:?}");
        mock.task.abort();
    }
}

/// Once the server is busy, it isn't asked for one message after the other.
#[tokio::test]
async fn a_busy_server_is_not_asked_for_each_message() {
    let server = MockJmap {
        max_objects_in_get: 40,
        trouble: Arc::new(std::sync::Mutex::new(Some(Trouble::ConflictThenBusy))),
        ..MockJmap::default()
    };
    let (_dir, ctx, config, mock, ids) = many(server, 40, INBOX).await;
    for id in &ids {
        act(&ctx, id, ActionKind::Archive, NOWHERE).await;
    }
    let requests = mock.calls("request").len();
    run_due(&ctx, &config, &mock).await;
    // A request takes 16 calls, one of which asks where the mail is then.
    let sizes = sizes(&mock, "update");
    assert_eq!((sizes[0], &sizes[1..]), (40, &[1; 15][..]));
    assert_eq!(mock.calls("request").len(), requests + 2);
    assert_eq!(states(&ctx).await, [("pending".to_owned(), 40)]);
    mock.task.abort();
}

/// Each turn gets further, even one whose time is over as it starts, and says
/// whether there is more.
#[tokio::test]
async fn a_turn_that_is_over_leaves_the_rest_to_the_next() {
    for (kind, mailbox, change) in [
        (ActionKind::Archive, INBOX, "update"),
        (ActionKind::DeletePermanently, TRASH, "destroy"),
    ] {
        let (_dir, ctx, config, mock, ids) = many(MockJmap::default(), 25, mailbox).await;
        for id in &ids {
            act(&ctx, id, kind, NOWHERE).await;
        }
        let over = Instant::now();
        for (parts, more) in [(1, true), (2, true), (3, false)] {
            let turn = execute_actions_until(&ctx, &config, &mock.connected, over);
            assert_eq!(turn.await.unwrap(), more, "{kind:?}");
            assert_eq!(sizes(&mock, change), [10, 10, 5][..parts], "{kind:?}");
        }
        mock.task.abort();
    }
}

/// Undo can take back what is planned until it goes out. What comes after it
/// is next then, and doesn't wait for another check.
#[tokio::test]
async fn what_undo_takes_back_holds_nothing_up() {
    let (_dir, ctx, config, mock, ids) = many(MockJmap::default(), 2, INBOX).await;
    let archived = act(&ctx, &ids[0], ActionKind::Archive, NOWHERE).await;
    mark_inbox_read(&ctx).await;
    // Undo is polled first, so it comes before any other write. It waits until
    // the plan is read.
    let (tell, planned) = std::sync::mpsc::channel();
    let ends = Instant::now() + Duration::from_secs(60);
    let turn = execute_actions_until(&ctx, &config, &mock.connected, ends);
    let undone = ctx.db.write(move |conn| {
        planned.recv_timeout(Duration::from_secs(30)).unwrap();
        crate::revert_actions(conn, &[archived])
    });
    let told = ctx.db.read(move |_| Ok(tell.send(()).is_ok()));
    let (undone, more, told) = tokio::join!(biased; undone, turn, told);
    assert!(told.unwrap());
    assert!(undone.unwrap().any);
    assert!(!more.unwrap());
    let ended = [("cancelled".to_owned(), 1), ("done".to_owned(), 1)];
    assert_eq!(states(&ctx).await, ended);
    assert_eq!(there(&mock, &ids[0]), [INBOX]);
    mock.task.abort();
}

/// The worker doesn't try over and over what can't be claimed.
#[tokio::test]
async fn a_turn_ends_when_nothing_can_be_claimed() {
    let (_dir, ctx, config, mock, ids) = many(MockJmap::default(), 1, INBOX).await;
    act(&ctx, &ids[0], ActionKind::Archive, NOWHERE).await;
    let never = "CREATE TRIGGER never BEFORE UPDATE OF state ON pending_actions
                 WHEN NEW.state = 'inflight' BEGIN SELECT RAISE(IGNORE); END";
    let never = ctx.db.write(move |conn| Ok(conn.execute_batch(never)?));
    never.await.unwrap();
    let ends = Instant::now() + Duration::from_secs(60);
    let turn = execute_actions_until(&ctx, &config, &mock.connected, ends);
    assert!(!turn.await.unwrap());
    assert_eq!(states(&ctx).await, [("pending".to_owned(), 1)]);
    mock.task.abort();
}

/// Another app deleted mail for good that is marked, moved or deleted here.
#[tokio::test]
async fn mail_the_server_no_longer_has_goes_here_too() {
    let mail: [(&str, &[&str]); 4] = [
        ("marked", &[INBOX]),
        ("moved", &[INBOX]),
        ("deleted", &[TRASH]),
        ("kept", &[INBOX]),
    ];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    for id in ["marked", "moved", "deleted"] {
        mock.places
            .lock()
            .unwrap()
            .insert(id.to_owned(), Value::Null);
    }
    act(&ctx, "marked", ActionKind::MarkRead, NOWHERE).await;
    act(&ctx, "moved", ActionKind::Archive, NOWHERE).await;
    act(&ctx, "deleted", ActionKind::DeletePermanently, NOWHERE).await;
    act(&ctx, "kept", ActionKind::Archive, NOWHERE).await;
    run_due(&ctx, &config, &mock).await;
    for id in ["marked", "moved", "deleted"] {
        assert!(here(&ctx, id).await.is_empty(), "{id}");
    }
    assert_eq!(here(&ctx, "kept").await, [ARCHIVE]);
    // Nothing is left of the mail to wait for.
    assert!(!states(&ctx).await.iter().any(|(state, _)| state != "done"));
    mock.task.abort();
}

/// A change to a whole mailbox keeps its place among those of its messages.
#[tokio::test]
async fn a_whole_mailbox_is_marked_read_in_its_turn() {
    let (_dir, ctx, config, mock, ids) = many(MockJmap::default(), 3, INBOX).await;
    act(&ctx, &ids[0], ActionKind::Star, NOWHERE).await;
    mark_inbox_read(&ctx).await;
    act(&ctx, &ids[1], ActionKind::MarkUnread, NOWHERE).await;
    run_due(&ctx, &config, &mock).await;
    let keywords = |id: &String| mock.places.lock().unwrap()[id]["keywords"].clone();
    assert_eq!(keywords(&ids[0]), json!({"$flagged": true, "$seen": true}));
    assert_eq!(keywords(&ids[1]), json!({}));
    assert_eq!(keywords(&ids[2]), json!({"$seen": true}));
    assert_eq!(states(&ctx).await, [("done".to_owned(), 3)]);
    mock.task.abort();
}

/// The server makes a change, and its answer is lost. Undo takes it back there
/// too, though the change still waits here to go out again.
#[tokio::test]
async fn undo_reaches_the_server_after_a_lost_answer() {
    for kind in [ActionKind::Archive, ActionKind::MarkRead, ActionKind::Star] {
        let trouble = Arc::<std::sync::Mutex<Option<Trouble>>>::default();
        let server = MockJmap {
            trouble: trouble.clone(),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock, _) = many(server, 1, INBOX).await;
        let place = || mock.places.lock().unwrap()["E0"].clone();
        let before = place();
        let id = act(&ctx, "E0", kind, NOWHERE).await;
        *trouble.lock().unwrap() = Some(Trouble::AnswerLost);
        run_due(&ctx, &config, &mock).await;
        *trouble.lock().unwrap() = None;
        assert_ne!(place(), before, "{kind:?}");
        let undone = ctx.db.write(move |conn| {
            let undone = crate::revert_actions(conn, &[id])?;
            Ok(undone.any)
        });
        assert!(undone.await.unwrap());
        retry_now(&ctx).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(place(), before, "{kind:?}");
        mock.task.abort();
    }
}
