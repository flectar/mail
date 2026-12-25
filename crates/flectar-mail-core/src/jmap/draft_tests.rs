//! Saving a draft on a JMAP server that already has one version of it, when
//! the save is refused or stops halfway (#1493).

use super::filing_tests::run_due;
use super::*;

/// A server that has the draft as Email `E1` and keeps what it imports, with
/// a save of the draft that waits.
async fn with_save(
    server: MockJmap,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64, i64) {
    let (dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        imported: Some(Arc::default()),
        ..server
    })
    .await;
    let save = save(&ctx, draft).await;
    (dir, ctx, config, mock, draft, save)
}

async fn save(ctx: &SyncCtx, draft: i64) -> i64 {
    let queued = ctx.db.write(move |conn| {
        let payload = json!({ "draftId": draft });
        repo::actions::enqueue(conn, 1, "save_draft", Some(draft), Some(40), &payload, None)
    });
    queued.await.unwrap()
}

async fn try_all_again(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
    let due = ctx.db.write(|conn| {
        let sql = "UPDATE pending_actions SET not_before = 0 WHERE state = 'pending'";
        Ok(conn.execute(sql, [])?)
    });
    due.await.unwrap();
    run_due(ctx, config, mock).await;
}

/// The versions of the draft that the server has.
fn there(mock: &Mock) -> Vec<String> {
    let places = mock.places.lock().unwrap();
    let there = places.iter().filter(|(_, place)| !place.is_null());
    let mut there = there.map(|(id, _)| id.clone()).collect::<Vec<_>>();
    there.sort();
    there
}

/// The Emails that the messages here stand for, one for each draft shown.
async fn here(ctx: &SyncCtx) -> Vec<Option<String>> {
    let here = ctx.db.read(|conn| {
        let mut messages = conn.prepare("SELECT jmap_id FROM messages ORDER BY id")?;
        let messages = messages.query_map([], |row| row.get(0))?;
        Ok(messages.collect::<rusqlite::Result<Vec<_>>>()?)
    });
    here.await.unwrap()
}

/// The save adds the new version first, and then the one before it goes.
#[tokio::test]
async fn a_save_adds_the_new_version_before_the_old_one_goes() {
    let (_dir, ctx, config, mock, _, save) = with_save(MockJmap::default()).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    let place = |wanted: &str| {
        let calls = mock.calls.lock().unwrap();
        calls.iter().position(|(method, arguments)| {
            method == wanted && (wanted != "Email/set" || arguments["destroy"][0] == "E1")
        })
    };
    assert!(place("Email/import").unwrap() < place("Email/set").unwrap());
    assert_eq!(there(&mock), ["E-uploaded-1"]);
    assert_eq!(here(&ctx).await, [Some("E-uploaded-1".to_owned())]);
    mock.task.abort();
}

/// The server took the new version, but its answer was lost. Until the save
/// is tried again the draft shows once here, and then one version is left on
/// the server.
#[tokio::test]
async fn an_interrupted_save_leaves_one_draft() {
    for synced in [false, true] {
        let new = json!({"created": ["E-uploaded-1"], "updated": [], "destroyed": []});
        let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap {
            lose_import: Arc::new(AtomicBool::new(true)),
            changes: Some(new),
            ..MockJmap::default()
        })
        .await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, save).await.0, "pending");
        assert_eq!(there(&mock), ["E-uploaded-1", "E1"]);
        assert_eq!(here(&ctx).await, [Some("E1".to_owned())]);

        if synced {
            let stands = ctx.db.write(|conn| {
                let sql = "UPDATE jmap_sync_state SET email_state = 'state-0'";
                Ok(conn.execute(sql, [])?)
            });
            stands.await.unwrap();
            run_sync(&ctx, &config, &mock.connected).await.unwrap();
            assert_eq!(here(&ctx).await.len(), 1);
            assert!(is_draft(&ctx, draft).await);
        }
        try_all_again(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, save).await.0, "done", "synced: {synced}");
        let left = there(&mock);
        assert_eq!(left.len(), 1, "synced: {synced}, {left:?}");
        assert_ne!(left, ["E1"]);
        assert_eq!(here(&ctx).await, [left.first().cloned()]);
        mock.task.abort();
    }
}

/// The draft was changed after the save that stopped. What that left on the
/// server isn't taken for the draft as it is now.
#[tokio::test]
async fn a_newer_save_replaces_what_an_interrupted_one_left() {
    let (_dir, ctx, config, mock, draft, first) = with_save(MockJmap {
        lose_import: Arc::new(AtomicBool::new(true)),
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    let cancelled = ctx
        .db
        .write(move |conn| repo::actions::set_state(conn, first, "cancelled", None));
    cancelled.await.unwrap();
    let second = save(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, second).await.0, "done");
    assert_eq!(there(&mock), ["E-uploaded-2"]);
    assert_eq!(here(&ctx).await, [Some("E-uploaded-2".to_owned())]);
    mock.task.abort();
}

/// Deleting a draft whose save stopped halfway deletes both versions, and a
/// sync before that brings neither back.
#[tokio::test]
async fn a_draft_deleted_after_an_interrupted_save_stays_deleted() {
    let new = json!({"created": ["E-uploaded-1", "E1"], "updated": [], "destroyed": []});
    let (_dir, ctx, config, mock, draft, _) = with_save(MockJmap {
        lose_import: Arc::new(AtomicBool::new(true)),
        changes: Some(new),
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    // As `Core::delete_draft` does it.
    let deleted = ctx.db.write(move |conn| {
        assert!(repo::draft_versions::interrupted_by(conn, draft)?.is_some());
        conn.execute(
            "UPDATE pending_actions SET state = 'cancelled' WHERE state = 'pending'",
            [],
        )?;
        let known = Some("plans@mail.example");
        repo::draft_versions::remove(conn, 1, Some(40), Some("E1"), known)?;
        conn.execute("UPDATE jmap_sync_state SET email_state = 'state-0'", [])?;
        repo::messages::delete(conn, draft)
    });
    deleted.await.unwrap();

    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert!(here(&ctx).await.is_empty());
    run_due(&ctx, &config, &mock).await;
    assert!(there(&mock).is_empty(), "{:?}", there(&mock));
    assert!(here(&ctx).await.is_empty());
    mock.task.abort();
}

/// A server that takes only one Email with a Message-ID gets the draft's old
/// version out of the way first, when that is the one in the way or the
/// server doesn't say which is. When it then refuses the new one, the draft
/// stays here and is tried again.
#[tokio::test]
async fn a_server_that_takes_one_email_per_message_gets_the_new_version() {
    for refused_again in [false, true] {
        let (_dir, ctx, config, mock, _, save) = with_save(MockJmap {
            one_per_message: true,
            hides_existing: refused_again,
            ..MockJmap::default()
        })
        .await;
        if refused_again {
            put(
                &mock,
                "E9",
                json!({"mailboxIds": {"inbox-remote": true}, "keywords": {}}),
            );
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(mock.calls("Email/import").len(), 2);
        assert_eq!(destroyed(&mock), [json!("E1")]);
        if refused_again {
            assert_eq!(action(&ctx, save).await.0, "pending");
            assert_eq!(here(&ctx).await, [None]);
            put(&mock, "E9", Value::Null);
            try_all_again(&ctx, &config, &mock).await;
        }
        assert_eq!(action(&ctx, save).await.0, "done");
        let left = there(&mock);
        assert_eq!(left.len(), 1, "{left:?}");
        assert_eq!(here(&ctx).await, [left.first().cloned()]);
        mock.task.abort();
    }
}

/// Put Email `id` where `place` says, or take it away.
fn put(mock: &Mock, id: &str, place: Value) {
    mock.places.lock().unwrap().insert(id.to_owned(), place);
}

/// The Email in the way of the new version is another one, such as a copy
/// filed elsewhere. The draft keeps the version it has on the server.
#[tokio::test]
async fn a_draft_stays_when_another_email_is_in_the_way() {
    let (_dir, ctx, config, mock, _, save) = with_save(MockJmap {
        one_per_message: true,
        ..MockJmap::default()
    })
    .await;
    put(
        &mock,
        "E9",
        json!({"mailboxIds": {"inbox-remote": true}, "keywords": {}}),
    );
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "pending");
    assert!(destroyed(&mock).is_empty(), "{:?}", destroyed(&mock));
    assert_eq!(there(&mock), ["E1", "E9"]);
    assert_eq!(here(&ctx).await, [Some("E1".to_owned())]);

    mock.task.abort();
}

/// A send failed for good after the answer to its import was lost. Sent
/// again, the draft goes out as it is now, and nothing else is left of it.
#[tokio::test]
async fn a_failed_send_queued_again_goes_out_as_the_draft_is_now() {
    for saved_before in [true, false] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1")],
            places: draft_e1(),
            imported: Some(Arc::default()),
            lose_import: Arc::new(AtomicBool::new(true)),
            ..MockJmap::default()
        })
        .await;
        if !saved_before {
            put(&mock, "E1", Value::Null);
            let unsaved = ctx
                .db
                .write(move |conn| repo::messages::forget_jmap_remote(conn, draft));
            unsaved.await.unwrap();
        }
        let send = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        assert!(there(&mock).contains(&"E-uploaded-1".to_owned()));
        let again = ctx.db.write(move |conn| {
            repo::actions::set_state(conn, send, "failed", Some("the server refused it"))?;
            let payload = json!({ "draftId": draft });
            repo::actions::queue_send_again(conn, send, now_ms(), &payload)
        });
        again.await.unwrap();
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, send).await.0, "done", "{saved_before}");
        let sent = mock.submissions.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{saved_before}");
        assert_eq!(sent[0]["emailId"], "E-uploaded-2", "{saved_before}");
        assert_eq!(there(&mock), ["E-uploaded-2"], "{saved_before}");
        mock.task.abort();
    }
}

/// The server's search doesn't know the version yet that an interrupted save
/// left. The next save and the deletion find it all the same.
#[tokio::test]
async fn a_version_that_the_search_does_not_know_yet_is_found() {
    for deleted in [false, true] {
        let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap {
            lose_import: Arc::new(AtomicBool::new(true)),
            search_behind: true,
            ..MockJmap::default()
        })
        .await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(there(&mock), ["E-uploaded-1", "E1"]);
        if deleted {
            let deleted = ctx.db.write(move |conn| {
                repo::actions::set_state(conn, save, "cancelled", None)?;
                let known = Some("plans@mail.example");
                repo::draft_versions::remove(conn, 1, Some(40), Some("E1"), known)?;
                repo::messages::delete(conn, draft)
            });
            deleted.await.unwrap();
            run_due(&ctx, &config, &mock).await;
            assert!(there(&mock).is_empty(), "{:?}", there(&mock));
        } else {
            try_all_again(&ctx, &config, &mock).await;
            assert_eq!(there(&mock), ["E-uploaded-2"]);
            assert_eq!(here(&ctx).await, [Some("E-uploaded-2".to_owned())]);
        }
        mock.task.abort();
    }
}

/// The server gets to an import that stopped only after the next save looked
/// for it. That save's import is refused then, and it looks again.
#[tokio::test]
async fn an_import_that_arrives_late_leaves_no_second_draft() {
    let late = Arc::new(AtomicBool::new(false));
    let (_dir, ctx, config, mock, _, save) = with_save(MockJmap {
        lose_import: Arc::new(AtomicBool::new(true)),
        late_import: Arc::clone(&late),
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    put(&mock, "E-uploaded-1", Value::Null);
    late.store(true, Ordering::SeqCst);
    try_all_again(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(there(&mock), ["E-uploaded-2"]);
    assert_eq!(here(&ctx).await, [Some("E-uploaded-2".to_owned())]);
    mock.task.abort();
}

/// The mail of a busy server changes before each import, so none that names a
/// state is taken. The save goes through without one in the end.
#[tokio::test]
async fn a_save_goes_through_on_a_server_whose_mail_keeps_changing() {
    let (_dir, ctx, config, mock, _, save) = with_save(MockJmap {
        lose_import: Arc::new(AtomicBool::new(true)),
        never_rests: true,
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    let before = mock.calls("Email/import").len();
    try_all_again(&ctx, &config, &mock).await;
    let tries = mock.calls("Email/import").split_off(before);
    let guarded = tries.iter().map(|tried| tried["ifInState"].is_string());
    assert_eq!(guarded.collect::<Vec<_>>(), [true, true, true, false]);
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(there(&mock), ["E-uploaded-2"]);
    assert_eq!(here(&ctx).await, [Some("E-uploaded-2".to_owned())]);
    mock.task.abort();
}

/// Mail that arrives while Drafts is read shows the version that an
/// interrupted save left on two pages. It is one version all the same.
#[tokio::test]
async fn a_version_shown_on_two_pages_counts_once() {
    let mut emails = vec![plans_draft("E1")];
    for other in 1..=8 {
        let mut draft = plans_draft(&format!("O{other}"));
        draft["messageId"] = json!([format!("other-{other}@mail.example")]);
        emails.push(draft);
    }
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails,
        places: draft_e1(),
        imported: Some(Arc::default()),
        lose_import: Arc::new(AtomicBool::new(true)),
        pages_overlap: true,
        ..MockJmap::default()
    })
    .await;
    let save = save(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock), ["E-uploaded-1", "E1"]);
    try_all_again(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(there(&mock), ["E-uploaded-2"]);
    mock.task.abort();
}

/// A sync finds what a save left that isn't tried again. The draft goes on
/// with that version and keeps the text it has here.
#[tokio::test]
async fn a_version_found_by_a_sync_leaves_the_text_here() {
    let new = json!({"created": ["E-uploaded-1"], "updated": [], "destroyed": []});
    let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap {
        lose_import: Arc::new(AtomicBool::new(true)),
        changes: Some(new),
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    let changed = ctx.db.write(move |conn| {
        repo::actions::set_state(conn, save, "cancelled", None)?;
        conn.execute("UPDATE jmap_sync_state SET email_state = 'state-0'", [])?;
        let newer = "UPDATE messages SET subject = 'Newer plans' WHERE id = ?1";
        Ok(conn.execute(newer, [draft])?)
    });
    changed.await.unwrap();
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(here(&ctx).await, [Some("E-uploaded-1".to_owned())]);
    let kept = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, draft)?.unwrap().subject));
    assert_eq!(kept.await.unwrap(), "Newer plans");
    mock.task.abort();
}

/// Another message here, in a conversation of its own that is the server's
/// `t-imported`: Email `email` in the folder with `role`. As a draft it has
/// the Message-ID of the draft of [`with_draft`].
async fn beside(ctx: &SyncCtx, role: &'static str, email: &'static str) -> i64 {
    let added = ctx.db.write(move |conn| {
        let folder = repo::folders::by_jmap_role(conn, 1, role)?.unwrap();
        conn.execute(
            "INSERT INTO threads (id, account_id, jmap_id, subject_norm, last_message_at)
             VALUES (41, 1, 't-imported', 'plans', 1)",
            [],
        )?;
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, to_json, date, is_read, is_draft, jmap_id)
             VALUES (41, 1, ?1, IIF(?2, 'plans', 'question') || '@mail.example', 'Plans',
                     'reader@mail.example',
                     '[{\"name\":\"Alice\",\"email\":\"alice@mail.example\"}]', 1, 1, ?2, ?3)",
            params![folder.id, role == roles::DRAFTS, email],
        )?;
        Ok(conn.last_insert_rowid())
    });
    added.await.unwrap()
}

/// The messages here, each with its Email, its subject and the server's id of
/// its conversation, and the number of conversations.
type Shown = (Vec<(i64, Option<String>, String, Option<String>)>, i64);

async fn shown(ctx: &SyncCtx) -> Shown {
    let shown = ctx.db.read(|conn| {
        let mut messages = conn.prepare(
            "SELECT m.id, m.jmap_id, m.subject, t.jmap_id
             FROM messages m JOIN threads t ON t.id = m.thread_id ORDER BY m.id",
        )?;
        let messages = messages.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        let messages = messages.collect::<rusqlite::Result<Vec<_>>>()?;
        let threads = conn.query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))?;
        Ok((messages, threads))
    });
    shown.await.unwrap()
}

/// The server puts the draft into a conversation that is here already as
/// another one. The draft joins that, and its own goes.
#[tokio::test]
async fn a_draft_joins_the_conversation_the_server_puts_it_in() {
    for sends in [false, true] {
        let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap::default()).await;
        let question = beside(&ctx, roles::INBOX, "E-question").await;
        let queued = match sends {
            true => send_of(&ctx, draft, json!({})).await,
            false => save,
        };
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, queued).await.0, "done", "sends: {sends}");
        let (messages, threads) = shown(&ctx).await;
        let joined = messages
            .iter()
            .map(|(id, _, _, thread)| (*id, thread.as_deref()))
            .collect::<Vec<_>>();
        let conversation = Some("t-imported");
        let both = [(draft, conversation), (question, conversation)];
        assert_eq!(joined, both, "sends: {sends}");
        assert_eq!(threads, 1, "sends: {sends}");
        assert_eq!(there(&mock).len(), 1, "sends: {sends}");
        mock.task.abort();
    }
}
