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

pub(super) async fn save(ctx: &SyncCtx, draft: i64) -> i64 {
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
        let noted = repo::draft_versions::noted_imports(conn, draft)?;
        assert_eq!(noted.len(), 1);
        conn.execute(
            "UPDATE pending_actions SET state = 'cancelled' WHERE state = 'pending'",
            [],
        )?;
        let left = Some(("plans@mail.example", noted.as_slice()));
        repo::draft_versions::remove(conn, 1, Some(40), Some("E1"), left)?;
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
                let noted = repo::draft_versions::noted_imports(conn, draft)?;
                let left = Some(("plans@mail.example", noted.as_slice()));
                repo::draft_versions::remove(conn, 1, Some(40), Some("E1"), left)?;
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

/// A draft that joins another conversation leaves the snooze of its own to the
/// mail that stays there.
#[tokio::test]
async fn a_conversation_a_draft_leaves_stays_snoozed() {
    let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap::default()).await;
    beside(&ctx, roles::INBOX, "E-question").await;
    let wake_at = now_ms() + 86_400_000;
    let left = ctx.db.write(move |conn| {
        let left = repo::messages::get_row(conn, draft)?.unwrap().thread_id;
        let inbox = repo::folders::by_jmap_role(conn, 1, roles::INBOX)?.unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, date, is_read, jmap_id)
             VALUES (?1, 1, ?2, 'other@mail.example', 'Plans', 'alice@mail.example', 1, 1,
                     'E-other')",
            params![left, inbox.id],
        )?;
        repo::snoozes::set(conn, left.unwrap(), 1, wake_at, Some(inbox.id))?;
        Ok(left.unwrap())
    });
    let left = left.await.unwrap();
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    let after = ctx.db.read(move |conn| {
        let joined = repo::messages::get_row(conn, draft)?.unwrap().thread_id;
        let mut snoozes = conn.prepare("SELECT thread_id, wake_at FROM snoozes")?;
        let snoozes = snoozes
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
        Ok((joined, snoozes))
    });
    assert_eq!(after.await.unwrap(), (Some(41), vec![(left, wake_at)]));
    mock.task.abort();
}

/// The draft of [`with_draft`] twice, as a lost answer left it: linked to no
/// Email, and the server's copy, Email `E1`, that a sync added and whose text
/// is here, without its original, as mail is downloaded unless set otherwise.
/// Returns the draft and that copy.
async fn with_copy(
    server: MockJmap,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64, i64) {
    let mut emails = server.emails.clone();
    emails.push(plans_draft("E1"));
    let (dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails,
        places: draft_e1(),
        imported: Some(Arc::default()),
        ..server
    })
    .await;
    let written = ctx.db.write(move |conn| {
        conn.execute(
            "INSERT INTO message_bodies (message_id, text_body, html_body)
             VALUES (?1, 'Lunch at noon?', '<div>Lunch at <b>noon</b>?</div>')",
            [draft],
        )?;
        conn.execute(
            "UPDATE messages SET body_state = 'cached' WHERE id = ?1",
            [draft],
        )?;
        repo::messages::forget_jmap_remote(conn, draft)
    });
    written.await.unwrap();
    let (_, raw) = build_draft_message(&ctx, &config, &mock.connected, draft)
        .await
        .unwrap();
    let copy = beside(&ctx, roles::DRAFTS, "E1").await;
    let stored = store_copy(&mock, "E1", raw);
    let stored = ctx.db.write(move |conn| {
        conn.execute(
            "UPDATE messages SET internal_date = date,
                    bcc_json = (SELECT bcc_json FROM messages WHERE id = ?2) WHERE id = ?1",
            [copy, draft],
        )?;
        stored(conn, copy)
    });
    stored.await.unwrap();
    (dir, ctx, config, mock, draft, copy)
}

/// Have the server keep `raw` as the message of `email`. Returns what stores
/// that in a message here as [`persist_bodies`] does. A server may end lines
/// its own way.
fn store_copy(
    mock: &Mock,
    email: &str,
    raw: Vec<u8>,
) -> impl FnOnce(&Connection, i64) -> Result<()> + use<> {
    let parsed = crate::mime::parse_message(&raw).unwrap();
    let blob = format!("blob-{email}");
    let mut originals = mock.originals.lock().unwrap();
    originals.insert(blob.clone(), String::from_utf8(raw).unwrap());
    let text = parsed.text.map(|text| format!("{}\r\n", text.trim_end()));
    let (html, snippet) = (parsed.html, parsed.snippet);
    move |conn, id| {
        conn.execute(
            "UPDATE messages SET jmap_blob_id = ?2 WHERE id = ?1",
            params![id, blob],
        )?;
        let (text, html) = (text.as_deref(), html.as_deref());
        repo::messages::store_body(conn, id, text, html, None, false, Some(&snippet))
    }
}

pub(super) async fn run_sql(ctx: &SyncCtx, sql: &'static str, id: i64) {
    let ran = ctx.db.write(move |conn| Ok(conn.execute(sql, [id])?));
    ran.await.unwrap();
}

pub(super) async fn queue(ctx: &SyncCtx, sends: bool, draft: i64) -> i64 {
    match sends {
        true => send_of(ctx, draft, json!({})).await,
        false => save(ctx, draft).await,
    }
}

/// The Emails that were submitted.
fn submitted(mock: &Mock) -> Vec<Value> {
    let sent = mock.submissions.lock().unwrap();
    sent.iter().map(|sent| sent["emailId"].clone()).collect()
}

fn emails(ids: &[&str]) -> Vec<Option<String>> {
    ids.iter().map(|id| Some((*id).to_owned())).collect()
}

/// A draft that is here twice, both the same, becomes one when either is
/// saved or sent, here and on the server.
#[tokio::test]
async fn a_draft_that_is_here_twice_becomes_one() {
    for sends in [false, true] {
        for from_copy in [false, true] {
            let case = format!("sends: {sends}, from the copy: {from_copy}");
            let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
            let stays = if from_copy { copy } else { draft };
            let queued = queue(&ctx, sends, stays).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, queued).await.0, "done", "{case}");
            assert_eq!(there(&mock), ["E-uploaded-1"], "{case}");
            let (messages, threads) = shown(&ctx).await;
            let conversation = Some("t-imported".to_owned());
            let email = Some("E-uploaded-1".to_owned());
            assert_eq!(messages, [(stays, email, "Plans".to_owned(), conversation)]);
            assert_eq!(threads, 1, "{case}");
            assert_eq!(submitted(&mock).len(), usize::from(sends), "{case}");
            mock.task.abort();
        }
    }
}

/// Whatever someone changed in one of two copies of a draft, both stay, here
/// and on the server, when either is saved or sent.
#[tokio::test]
async fn copies_that_differ_both_stay() {
    for change in [
        "UPDATE messages SET subject = 'Newer plans', date = 2 WHERE id = ?1",
        "UPDATE messages SET to_json = '[]', date = 2 WHERE id = ?1",
        "UPDATE messages SET bcc_json = '[]', date = 2 WHERE id = ?1",
        "UPDATE message_bodies SET html_body = '<div>Dinner at <b>noon</b>?</div>'
         WHERE message_id = ?1",
        "UPDATE message_bodies SET text_body = 'Dinner?' WHERE message_id = ?1",
        "UPDATE messages SET is_starred = 1 WHERE id = ?1",
        "UPDATE messages SET importance = 1, date = 2 WHERE id = ?1",
        "INSERT INTO unfinished_recipients VALUES (?1, '[\"ali\"]', '[]', '[]')",
        "INSERT INTO draft_missing_files VALUES (?1, '[]')",
        "INSERT INTO agent_drafts (draft_id, agent, saved_at) VALUES (?1, 'Test agent', 1)",
    ] {
        for (of_copy, from_copy) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("{change}, of the copy: {of_copy}, from it: {from_copy}");
            let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
            run_sql(&ctx, change, if of_copy { copy } else { draft }).await;
            let sends = !change.contains("INSERT");
            let queued = queue(&ctx, sends, if from_copy { copy } else { draft }).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, queued).await.0, "done", "{case}");
            let (left, server): (_, &[&str]) = match from_copy {
                true => (
                    vec![None, Some("E-uploaded-1".to_owned())],
                    &["E-uploaded-1"],
                ),
                false => (emails(&["E-uploaded-1", "E1"]), &["E-uploaded-1", "E1"]),
            };
            assert_eq!(here(&ctx).await, left, "{case}");
            assert_eq!(there(&mock), server, "{case}");
            mock.task.abort();
        }
    }
}

/// A file that only one of the copies has keeps both.
#[tokio::test]
async fn copies_with_other_files_both_stay() {
    let (_dir, ctx, config, mock, draft, _) = with_copy(MockJmap::default()).await;
    let folder = ctx.paths.draft_attachments_dir();
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("menu.txt");
    std::fs::write(&file, "Soup").unwrap();
    let path = file.to_str().unwrap().to_owned();
    let attached = ctx.db.write(move |conn| {
        Ok(conn.execute(
            "INSERT INTO draft_attachments (draft_id, file_path, filename)
             VALUES (?1, ?2, 'menu.txt')",
            params![draft, path],
        )?)
    });
    attached.await.unwrap();
    let save = save(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(here(&ctx).await, emails(&["E-uploaded-1", "E1"]));
    assert!(file.exists());
    mock.task.abort();
}

/// A picture in the text, such as a logo in the signature, has another name in
/// each upload. The same one joins the copies all the same, and another one
/// keeps both. A copy whose text differs isn't even downloaded.
#[tokio::test]
async fn copies_with_the_same_picture_become_one() {
    for (copied, joins) in [("iVBORw0K", true), ("iVBORw0L", false), ("", false)] {
        let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
        let write = async |id: i64, picture: &'static str| {
            let written = ctx.db.write(move |conn| {
                let html = match picture {
                    "" => "<div>Lunch at <b>noon</b>?</div>".to_owned(),
                    _ => format!(
                        "<div>Lunch at <b>noon</b>?</div>\
                         <img src=\"data:image/png;base64,{picture}\">"
                    ),
                };
                let sql = "UPDATE message_bodies SET html_body = ?2 WHERE message_id = ?1";
                Ok(conn.execute(sql, params![id, html])?)
            });
            written.await.unwrap();
        };
        write(draft, copied).await;
        let (_, raw) = build_draft_message(&ctx, &config, &mock.connected, draft)
            .await
            .unwrap();
        let stored = store_copy(&mock, "E1", raw);
        ctx.db.write(move |conn| stored(conn, copy)).await.unwrap();
        write(draft, "iVBORw0K").await;
        let save = save(&ctx, draft).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, save).await.0, "done", "{copied}");
        let left: &[&str] = match joins {
            true => &["E-uploaded-1"],
            false => &["E-uploaded-1", "E1"],
        };
        assert_eq!(here(&ctx).await, emails(left), "{copied}");
        assert_eq!(there(&mock), left, "{copied}");
        let downloads = mock.downloads.lock().unwrap().len();
        assert_eq!(downloads, usize::from(!copied.is_empty()), "{copied}");
        mock.task.abort();
    }
}

/// A copy that can't be read stays, and the draft is saved and sent.
#[tokio::test]
async fn a_copy_that_cannot_be_read_stops_nothing() {
    for sends in [false, true] {
        let (_dir, ctx, config, mock, draft, _) = with_copy(MockJmap::default()).await;
        mock.originals
            .lock()
            .unwrap()
            .insert("blob-E1".to_owned(), String::new());
        let queued = queue(&ctx, sends, draft).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, queued).await.0, "done", "sends: {sends}");
        assert_eq!(here(&ctx).await, emails(&["E-uploaded-1", "E1"]));
        assert_eq!(there(&mock), ["E-uploaded-1", "E1"], "sends: {sends}");
        mock.task.abort();
    }
}

/// Another device scheduled the server's copy, which no sync has told of yet.
/// It stays scheduled, and this device doesn't send the message as well.
#[tokio::test]
async fn a_copy_scheduled_on_another_device_stays() {
    for sends in [false, true] {
        let (_dir, ctx, config, mock, draft, _) = with_copy(MockJmap::default()).await;
        put(&mock, "E1", waiting());
        let queued = queue(&ctx, sends, draft).await;
        run_due(&ctx, &config, &mock).await;
        let state = if sends { "failed" } else { "done" };
        assert_eq!(action(&ctx, queued).await.0, state);
        assert!(there(&mock).contains(&"E1".to_owned()), "sends: {sends}");
        assert!(submitted(&mock).is_empty(), "sends: {sends}");
        mock.task.abort();
    }
}

/// A copy that waits to be sent stays, also after its time came and it failed.
#[tokio::test]
async fn a_copy_that_waits_to_be_sent_stays() {
    for failed in [false, true] {
        let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
        let later = send_of(&ctx, copy, json!({"scheduled": true})).await;
        let waits = ctx.db.write(move |conn| {
            repo::actions::bump_attempt(conn, later, now_ms() + 3_600_000, "waits")?;
            if failed {
                repo::actions::set_state(conn, later, "failed", Some("refused"))?;
            }
            Ok(())
        });
        waits.await.unwrap();
        let save = save(&ctx, draft).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, save).await.0, "done", "failed: {failed}");
        let state = if failed { "failed" } else { "pending" };
        assert_eq!(action(&ctx, later).await.0, state);
        assert_eq!(here(&ctx).await, emails(&["E-uploaded-1", "E1"]));
        mock.task.abort();
    }
}

/// Nor does a copy go that someone has open.
#[tokio::test]
async fn a_copy_that_is_open_stays() {
    let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
    let hold = ctx
        .open_drafts
        .hold(copy, ctx.paths.draft_attachments_dir());
    let first = save(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    drop(hold);
    assert_eq!(action(&ctx, first).await.0, "done");
    assert_eq!(here(&ctx).await, emails(&["E-uploaded-1", "E1"]));
    mock.task.abort();
}

/// The server doesn't take the new version, so the copy stays as well.
#[tokio::test]
async fn a_copy_stays_until_the_draft_is_up() {
    let (_dir, ctx, config, mock, draft, _) = with_copy(MockJmap {
        refuse_imports: true,
        ..MockJmap::default()
    })
    .await;
    let save = save(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_ne!(action(&ctx, save).await.0, "done");
    assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())]);
    assert_eq!(there(&mock), ["E1"]);
    mock.task.abort();
}

/// Both copies are sent, one after the other. The second send ends with the
/// question whether it went out, and goes out when it's sent again.
#[tokio::test]
async fn a_second_send_of_a_draft_asks_first() {
    let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
    let changed = "UPDATE messages SET subject = 'Newer plans' WHERE id = ?1";
    run_sql(&ctx, changed, draft).await;
    send_of(&ctx, copy, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    let second = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    let (state, _, payload) = action(&ctx, second).await;
    // The user reads that it may already have been sent.
    assert_eq!(
        (state.as_str(), &payload["uncertain"]),
        ("failed", &json!(true))
    );
    assert_eq!(submitted(&mock), ["E-uploaded-1"]);
    let again = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, again).await.0, "done");
    assert_eq!(submitted(&mock), ["E-uploaded-1", "E-uploaded-2"]);
    mock.task.abort();
}

/// Another device sent the server's copy, which no sync has told of yet.
#[tokio::test]
async fn a_copy_sent_from_another_device_is_not_sent_again() {
    let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
    run_sql(&ctx, "DELETE FROM messages WHERE id = ?1", copy).await;
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    put(&mock, "E1", sent);
    let send = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "failed");
    assert!(submitted(&mock).is_empty());
    assert_eq!(there(&mock), ["E1"]);
    mock.task.abort();
}

/// The same on a server that can't search for a Message-ID, where the copy
/// itself tells. Nothing goes up then.
#[tokio::test]
async fn a_copy_sent_meanwhile_is_not_sent_again() {
    let (_dir, ctx, config, mock, draft, _) = with_copy(MockJmap {
        no_header_search: true,
        ..MockJmap::default()
    })
    .await;
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    put(&mock, "E1", sent);
    let send = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "failed");
    assert!(submitted(&mock).is_empty());
    assert_eq!(there(&mock), ["E1"]);
    assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())]);
    assert!(mock.calls("Email/import").is_empty());
    mock.task.abort();
}

/// Another device replaced the draft's Email with a text that isn't here yet,
/// whether the draft here is linked to the one before it or to none. What goes
/// up, or out, is the text here, and the other one stays on the server.
#[tokio::test]
async fn a_version_nobody_here_has_seen_stays() {
    for sends in [false, true] {
        for linked in [false, true] {
            let case = format!("sends: {sends}, linked: {linked}");
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E2")],
                imported: Some(Arc::default()),
                ..MockJmap::default()
            })
            .await;
            put(&mock, "E1", Value::Null);
            put(&mock, "E2", draft_in("drafts-remote"));
            if !linked {
                let unlink = "UPDATE messages SET jmap_id = NULL WHERE id = ?1";
                run_sql(&ctx, unlink, draft).await;
            }
            let queued = queue(&ctx, sends, draft).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, queued).await.0, "done", "{case}");
            // A save whose version is gone goes up with a new Message-ID, as
            // the other text can go out with the one before.
            let apart = linked && !sends;
            let ours = if apart {
                "E-uploaded-2"
            } else {
                "E-uploaded-1"
            };
            let id = message_id_of(&ctx, draft).await;
            assert_eq!(id.as_deref() != Some("plans@mail.example"), apart, "{case}");
            assert_eq!(there(&mock), [ours, "E2"], "{case}");
            assert_eq!(here(&ctx).await, emails(&[ours]), "{case}");
            let sent = submitted(&mock);
            assert_eq!(sent.len(), usize::from(sends), "{case}");
            assert!(sent.iter().all(|id| id == ours), "{case}");
            mock.task.abort();
        }
    }
}

/// The draft waits to be sent when another app replaces its Email `E1` with
/// its own text, `E2`, with the same Message-ID. A sync tells of that before
/// the send with `synced`, and `payload` is what the send says besides.
/// Returns the draft and the send, which ran.
async fn sent_beside_another_apps_text(
    payload: Value,
    synced: bool,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64, i64) {
    let change = json!({"created": ["E2"], "updated": [], "destroyed": ["E1"]});
    let mut theirs = plans_draft("E2");
    theirs["from"] = json!([{"name": "Reader", "email": "reader@mail.example"}]);
    let (dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![theirs],
        changes: Some(change),
        imported: Some(Arc::default()),
        ..MockJmap::default()
    })
    .await;
    put(&mock, "E1", Value::Null);
    put(&mock, "E2", draft_in("drafts-remote"));
    let send = send_of(&ctx, draft, payload).await;
    if synced {
        sync_again(&ctx, &config, &mock).await;
        assert_eq!(here(&ctx).await, emails(&["E1", "E2"]));
    }
    run_due(&ctx, &config, &mock).await;
    (dir, ctx, config, mock, draft, send)
}

/// The scheduled message goes out as it is here, and the other app's text
/// stays a draft.
#[tokio::test]
async fn a_scheduled_send_goes_out_beside_another_apps_text() {
    for synced in [true, false] {
        let (_dir, ctx, config, mock, draft, send) =
            sent_beside_another_apps_text(json!({"scheduled": true}), synced).await;
        assert_eq!(action(&ctx, send).await.0, "done", "synced: {synced}");
        assert_eq!(submitted(&mock), ["E-uploaded-1"], "synced: {synced}");
        assert_eq!(there(&mock), ["E-uploaded-1", "E2"], "synced: {synced}");
        sync_again(&ctx, &config, &mock).await;
        assert_eq!(here(&ctx).await, emails(&["E-uploaded-1", "E2"]));
        assert!(!is_draft(&ctx, draft).await, "synced: {synced}");
        assert!(is_draft(&ctx, shown(&ctx).await.0[1].0).await);
        mock.task.abort();
    }
}

/// The send that checks first ended with nothing sent, and the draft is one of
/// its own that can be sent.
async fn ended_and_can_be_sent(
    (ctx, config, mock): (&SyncCtx, &AccountConfig, &Mock),
    (draft, send): (i64, i64),
    left: &[&str],
) {
    let (state, _, payload) = action(ctx, send).await;
    assert_eq!(state, "failed", "{left:?}");
    assert_ne!(payload["uncertain"], json!(true), "{left:?}");
    let said = ctx.db.read(move |conn| {
        let sql = "SELECT last_error FROM pending_actions WHERE id = ?1";
        Ok(conn.query_row(sql, [send], |row| row.get::<_, String>(0))?)
    });
    assert_eq!(said.await.unwrap(), crate::error::CHANGED_ELSEWHERE);
    assert!(submitted(mock).is_empty(), "{left:?}");
    assert_eq!(there(mock), left);
    assert!(is_draft(ctx, draft).await, "{left:?}");

    let again = send_of(ctx, draft, json!({})).await;
    run_due(ctx, config, mock).await;
    assert_eq!(action(ctx, again).await.0, "done", "{left:?}");
    assert_eq!(submitted(mock), ["E-uploaded-1"], "{left:?}");
    assert_eq!(there(mock), [&["E-uploaded-1"][..], left].concat());
}

/// The other version can be what the user wrote on another device, after
/// taking the schedule back there. So nothing goes out.
#[tokio::test]
async fn a_send_that_checks_first_ends_at_another_version() {
    for synced in [true, false] {
        let payload = json!({"scheduled": true, "checkFirst": true});
        let (_dir, ctx, config, mock, draft, send) =
            sent_beside_another_apps_text(payload, synced).await;
        sync_again(&ctx, &config, &mock).await;
        assert_eq!(here(&ctx).await, [None, Some("E2".to_owned())]);
        ended_and_can_be_sent((&ctx, &config, &mock), (draft, send), &["E2"]).await;
        mock.task.abort();
    }
}

/// The user threw the message away on another device.
#[tokio::test]
async fn a_send_that_checks_first_ends_when_the_draft_is_gone() {
    for trashed in [true, false] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: Vec::from_iter(trashed.then(|| plans_draft("E1"))),
            imported: Some(Arc::default()),
            ..MockJmap::default()
        })
        .await;
        let folder = "INSERT INTO folders (account_id, path, role, jmap_id)
                      VALUES (?1, 'Trash', 'trash', 'trash-remote')";
        run_sql(&ctx, folder, 1).await;
        let (place, left): (_, &[&str]) = match trashed {
            true => (draft_in("trash-remote"), &["E1"]),
            false => (Value::Null, &[]),
        };
        put(&mock, "E1", place);
        let send = send_of(&ctx, draft, json!({"scheduled": true, "checkFirst": true})).await;
        run_due(&ctx, &config, &mock).await;
        ended_and_can_be_sent((&ctx, &config, &mock), (draft, send), left).await;
        mock.task.abort();
    }
}

/// The same on a device that sends the draft for the one that scheduled it. The
/// draft stays that device's.
#[tokio::test]
async fn a_send_for_another_device_that_checks_first_ends_too() {
    for trashed in [true, false] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: Vec::from_iter(trashed.then(|| plans_draft("E1"))),
            ..MockJmap::default()
        })
        .await;
        let folder = "INSERT INTO folders (account_id, path, role, jmap_id)
                      VALUES (?1, 'Trash', 'trash', 'trash-remote')";
        run_sql(&ctx, folder, 1).await;
        let place = match trashed {
            true => draft_in("trash-remote"),
            false => Value::Null,
        };
        put(&mock, "E1", place);
        let payload = json!({
            "scheduled": true, "checkFirst": true, "asIs": true, "jmapPreparedEmailId": "E1",
        });
        let send = send_of(&ctx, draft, payload).await;
        run_due(&ctx, &config, &mock).await;
        let (state, _, payload) = action(&ctx, send).await;
        assert_eq!(state, "failed", "{trashed}");
        assert_ne!(payload["uncertain"], json!(true), "{trashed}");
        assert!(submitted(&mock).is_empty(), "{trashed}");
        assert_eq!(here(&ctx).await, emails(&["E1"]), "{trashed}");
        mock.task.abort();
    }
}

/// The device that scheduled the draft has just saved it again, and shares the
/// new version next. The send here waits for that.
#[tokio::test]
async fn a_send_for_another_device_waits_for_the_version_just_saved() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E2")],
        ..MockJmap::default()
    })
    .await;
    put(&mock, "E1", Value::Null);
    put(&mock, "E2", draft_in("drafts-remote"));
    let payload = json!({
        "scheduled": true, "checkFirst": true, "asIs": true, "jmapPreparedEmailId": "E1",
    });
    let send = send_of(&ctx, draft, payload).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "pending");
    assert!(submitted(&mock).is_empty());
    mock.task.abort();
}

/// Another device sends the draft as the server has it, while the draft is
/// scheduled here and its newer text waits to go up. The send would take the
/// older text for its own, so it ends with the question.
#[tokio::test]
async fn a_save_of_a_scheduled_draft_sent_elsewhere_ends_the_send() {
    for when in ["before", "synced", "during"] {
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1")],
            places: draft_e1(),
            changes: Some(json!({"created": [], "updated": ["E1"], "destroyed": []})),
            imported: Some(Arc::default()),
            sent_meanwhile: (when == "during").then_some("E1"),
            ..MockJmap::default()
        })
        .await;
        written_since(&ctx, draft).await;
        let send = send_of(&ctx, draft, json!({"scheduled": true})).await;
        let later = "UPDATE pending_actions SET not_before = 99999999999999 WHERE id = ?1";
        run_sql(&ctx, later, send).await;
        let saves = save(&ctx, draft).await;
        if when != "during" {
            let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
            put(&mock, "E1", sent);
        }
        if when == "synced" {
            sync_again(&ctx, &config, &mock).await;
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saves).await.0, "done", "{when}");
        let (state, _, payload) = action(&ctx, send).await;
        assert_eq!(
            (state.as_str(), &payload["uncertain"]),
            ("failed", &json!(true)),
            "{when}"
        );
        assert!(submitted(&mock).is_empty(), "{when}");
        // The upload before the save learned of it had that one's Message-ID.
        let ours = "E-uploaded-2";
        assert_eq!(there(&mock), [ours, "E1"], "{when}");
        assert_eq!(here(&ctx).await, emails(&[ours, "E1"]), "{when}");
        assert!(is_draft(&ctx, draft).await, "{when}");

        let again = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, again).await.0, "done", "{when}");
        assert_eq!(submitted(&mock).len(), 1, "{when}");
        mock.task.abort();
    }
}

async fn message_id_of(ctx: &SyncCtx, draft: i64) -> Option<String> {
    let row = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, draft));
    row.await.unwrap().unwrap().message_id
}

/// Whether a message that went out with the draft's Message-ID is taken for an
/// older text.
async fn in_doubt(ctx: &SyncCtx, draft: i64) -> bool {
    let newer = ctx
        .db
        .read(move |conn| repo::actions::may_have_newer_text(conn, draft));
    newer.await.unwrap()
}

/// While a save of the draft runs, the record of its schedule says that the
/// message went out from another device. The person is asked once, and the text
/// here is saved again with a Message-ID of its own.
#[tokio::test]
async fn a_schedule_that_ends_during_a_save_has_the_draft_saved_again() {
    let (_dir, ctx, config, mock, draft, saves) = with_save(MockJmap {
        // Long enough to end the schedule before the answer.
        delay: Some(|method, _| (method == "Email/import").then_some(Duration::from_secs(1))),
        ..MockJmap::default()
    })
    .await;
    written_since(&ctx, draft).await;
    let send = send_of(&ctx, draft, json!({"scheduled": true})).await;
    let later = "UPDATE pending_actions SET not_before = 99999999999999 WHERE id = ?1";
    run_sql(&ctx, later, send).await;
    let ends = async {
        while mock.calls("Email/import").is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(action(&ctx, saves).await.0, "inflight");
        let ended = ctx
            .db
            .write(move |conn| crate::device_sync::end_newer(conn, send));
        assert!(ended.await.unwrap());
        message_id_of(&ctx, draft).await
    };
    let (ran, own) = tokio::join!(execute_actions(&ctx, &config, &mock.connected), ends);
    ran.unwrap();
    assert_ne!(own.as_deref(), Some("plans@mail.example"));
    run_due(&ctx, &config, &mock).await;
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(
        (state.as_str(), &payload["uncertain"]),
        ("failed", &json!(true))
    );
    assert_eq!(mock.calls("Email/import").len(), 2);
    assert_eq!(there(&mock), ["E-uploaded-2"]);
    assert_eq!(here(&ctx).await, emails(&["E-uploaded-2"]));
    assert_eq!(message_id_of(&ctx, draft).await, own);
    assert!(!in_doubt(&ctx, draft).await);

    let again = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, again).await.0, "done");
    assert_eq!(submitted(&mock).len(), 1);
    mock.task.abort();
}

/// Another app replaces the Email of a scheduled draft with one of its own and
/// sends that, with the same Message-ID, before the newer text here goes up.
/// Whether a sync tells of it after that, or the send that checks first, it
/// isn't taken for the text here.
#[tokio::test]
async fn a_scheduled_draft_replaced_and_sent_elsewhere_is_asked_about() {
    for when in ["before", "during", "interrupted"] {
        for synced in [true, false] {
            let case = format!("{when}, synced: {synced}");
            let change = json!({"created": ["E2"], "updated": [], "destroyed": ["E1"]});
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1"), plans_draft("E2")],
                places: draft_e1(),
                changes: Some(change),
                imported: Some(Arc::default()),
                lose_import: Arc::new(AtomicBool::new(when == "interrupted")),
                replaced_meanwhile: (when == "during").then_some("E2"),
                ..MockJmap::default()
            })
            .await;
            put(&mock, "E2", Value::Null);
            written_since(&ctx, draft).await;
            let send = send_of(&ctx, draft, json!({"scheduled": true})).await;
            let later = "UPDATE pending_actions SET not_before = 99999999999999 WHERE id = ?1";
            run_sql(&ctx, later, send).await;
            let saves = save(&ctx, draft).await;
            if when == "interrupted" {
                run_due(&ctx, &config, &mock).await;
                assert_eq!(action(&ctx, saves).await.0, "pending", "{case}");
            }
            if when != "during" {
                let sent =
                    json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
                put(&mock, "E1", Value::Null);
                put(&mock, "E2", sent);
            }
            let now = "UPDATE pending_actions SET not_before = 0 WHERE id = ?1";
            run_sql(&ctx, now, saves).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, saves).await.0, "done", "{case}");
            assert_eq!(action(&ctx, send).await.0, "pending", "{case}");
            assert_eq!(
                message_id_of(&ctx, draft).await.as_deref(),
                Some("plans@mail.example"),
                "{case}"
            );
            assert!(in_doubt(&ctx, draft).await, "{case}");

            if synced {
                sync_again(&ctx, &config, &mock).await;
                let ended = ctx
                    .db
                    .write(move |conn| repo::sent_drafts::end_if_sent(conn, draft));
                assert_eq!(ended.await.unwrap(), Some(send), "{case}");
            } else {
                let checks = "UPDATE pending_actions
                              SET payload = json_set(payload, '$.checkFirst', json('true')),
                                  not_before = 0
                              WHERE id = ?1";
                run_sql(&ctx, checks, send).await;
            }
            run_due(&ctx, &config, &mock).await;
            let (state, _, payload) = action(&ctx, send).await;
            assert_eq!(
                (state.as_str(), &payload["uncertain"]),
                ("failed", &json!(true)),
                "{case}"
            );
            assert!(submitted(&mock).is_empty(), "{case}");
            assert!(is_draft(&ctx, draft).await, "{case}");

            // It goes out as a message of its own, in the place of the version
            // that had the other one's Message-ID.
            let again = send_of(&ctx, draft, json!({})).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, again).await.0, "done", "{case}");
            let left = there(&mock);
            assert_eq!(left.len(), 2, "{case}: {left:?}");
            assert_eq!(left[1], "E2", "{case}");
            assert_eq!(submitted(&mock), [left[0].as_str()], "{case}");
            let id = message_id_of(&ctx, draft).await;
            assert_ne!(id.as_deref(), Some("plans@mail.example"), "{case}");
            mock.task.abort();
        }
    }
}

/// The answer to the save of a scheduled draft is lost, and another app sends the
/// version that it made, or replaces that. The text here is a newer one by then,
/// so what went out isn't taken for it.
#[tokio::test]
async fn a_version_of_an_interrupted_save_sent_elsewhere_is_asked_about() {
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    for known in [true, false] {
        for replaced in [false, true] {
            for synced in [true, false] {
                let case = format!("known: {known}, replaced: {replaced}, synced: {synced}");
                let out = if replaced { "E3" } else { "E-uploaded-1" };
                let change = json!({"created": [out], "updated": [], "destroyed": []});
                let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                    emails: vec![plans_draft("E1"), plans_draft("E3")],
                    places: draft_e1(),
                    changes: Some(change),
                    imported: Some(Arc::default()),
                    lose_import: Arc::new(AtomicBool::new(true)),
                    ..MockJmap::default()
                })
                .await;
                put(&mock, "E3", Value::Null);
                if !known {
                    put(&mock, "E1", Value::Null);
                    let never = "UPDATE messages SET jmap_id = NULL WHERE id = ?1";
                    run_sql(&ctx, never, draft).await;
                }
                written_since(&ctx, draft).await;
                let send = send_of(&ctx, draft, json!({"scheduled": true})).await;
                let later = "UPDATE pending_actions SET not_before = 99999999999999 WHERE id = ?1";
                run_sql(&ctx, later, send).await;
                let saves = save(&ctx, draft).await;
                run_due(&ctx, &config, &mock).await;
                assert_eq!(action(&ctx, saves).await.0, "pending", "{case}");

                let now = "UPDATE pending_actions SET not_before = 0 WHERE id = ?1";
                run_sql(&ctx, now, saves).await;
                if replaced {
                    put(&mock, "E-uploaded-1", Value::Null);
                    put(&mock, "E3", draft_in("drafts-remote"));
                } else {
                    put(&mock, "E-uploaded-1", sent.clone());
                }
                run_due(&ctx, &config, &mock).await;
                assert_eq!(action(&ctx, saves).await.0, "done", "{case}");
                if replaced {
                    // That one goes out only now.
                    assert_eq!(action(&ctx, send).await.0, "pending", "{case}");
                    assert!(in_doubt(&ctx, draft).await, "{case}");
                    put(&mock, "E3", sent.clone());
                    if synced {
                        sync_again(&ctx, &config, &mock).await;
                        let ended = ctx
                            .db
                            .write(move |conn| repo::sent_drafts::end_if_sent(conn, draft));
                        assert_eq!(ended.await.unwrap(), Some(send), "{case}");
                    } else {
                        let checks = "UPDATE pending_actions
                                      SET payload = json_set(payload, '$.checkFirst', json('true')),
                                          not_before = 0
                                      WHERE id = ?1";
                        run_sql(&ctx, checks, send).await;
                    }
                    run_due(&ctx, &config, &mock).await;
                } else if synced {
                    sync_again(&ctx, &config, &mock).await;
                }
                let (state, _, payload) = action(&ctx, send).await;
                assert_eq!(
                    (state.as_str(), &payload["uncertain"]),
                    ("failed", &json!(true)),
                    "{case}"
                );
                assert!(submitted(&mock).is_empty(), "{case}");
                assert!(is_draft(&ctx, draft).await, "{case}");
                let id = message_id_of(&ctx, draft).await;
                assert_ne!(id.as_deref(), Some("plans@mail.example"), "{case}");

                // The text here goes out as a message of its own, and no older
                // draft is left.
                let again = send_of(&ctx, draft, json!({})).await;
                run_due(&ctx, &config, &mock).await;
                assert_eq!(action(&ctx, again).await.0, "done", "{case}");
                let ours = submitted(&mock);
                assert_eq!(ours.len(), 1, "{case}: {ours:?}");
                let mut left = vec![ours[0].as_str().unwrap().to_owned(), out.to_owned()];
                left.sort();
                assert_eq!(there(&mock), left, "{case}");
                mock.task.abort();
            }
        }
    }
}

/// The same before the draft is scheduled. The sent message shows here once the
/// save is done, so scheduling asks at once. One that goes out only later is
/// asked about when it shows. Where the version that this device knows is gone as
/// well, the save already gives the draft a Message-ID of its own.
#[tokio::test]
async fn a_version_of_an_interrupted_save_sent_elsewhere_is_known_to_a_later_schedule() {
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    for (replaced, known) in [(false, true), (true, true), (true, false)] {
        let case = format!("replaced: {replaced}, known: {known}");
        let out = if replaced { "E3" } else { "E-uploaded-1" };
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1"), plans_draft("E3")],
            places: draft_e1(),
            imported: Some(Arc::default()),
            lose_import: Arc::new(AtomicBool::new(true)),
            ..MockJmap::default()
        })
        .await;
        put(&mock, "E3", Value::Null);
        written_since(&ctx, draft).await;
        let saves = save(&ctx, draft).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saves).await.0, "pending", "{case}");

        if replaced {
            put(&mock, "E-uploaded-1", Value::Null);
            put(&mock, "E3", draft_in("drafts-remote"));
        } else {
            put(&mock, "E-uploaded-1", sent.clone());
        }
        if !known {
            put(&mock, "E1", Value::Null);
        }
        let now = "UPDATE pending_actions SET not_before = 0 WHERE id = ?1";
        run_sql(&ctx, now, saves).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saves).await.0, "done", "{case}");
        assert_eq!(
            here(&ctx).await.contains(&Some(out.to_owned())),
            !replaced,
            "only what went out shows as a message of its own, {case}"
        );
        let parted = ctx
            .db
            .write(move |conn| repo::draft_versions::part_if_out(conn, draft));
        assert_eq!(parted.await.unwrap().is_some(), !replaced, "{case}");
        let id = message_id_of(&ctx, draft).await;
        let keeps = replaced && known;
        assert_eq!(id.as_deref() == Some("plans@mail.example"), keeps, "{case}");
        send_of(&ctx, draft, json!({"scheduled": true})).await;
        if replaced {
            assert_eq!(in_doubt(&ctx, draft).await, keeps, "in_doubt, {case}");
        }
        mock.task.abort();
    }
}

/// Most uploads whose answer is lost never arrived. The save that is due again
/// leaves no doubt then, so what another device sends is the text here.
#[tokio::test]
async fn a_save_that_never_arrived_leaves_no_doubt() {
    for no_header_search in [false, true] {
        let (_dir, ctx, config, mock, draft, saves) = with_save(MockJmap {
            lose_import: Arc::new(AtomicBool::new(true)),
            no_header_search,
            ..MockJmap::default()
        })
        .await;
        written_since(&ctx, draft).await;
        let send = send_of(&ctx, draft, json!({"scheduled": true})).await;
        let later = "UPDATE pending_actions SET not_before = 99999999999999 WHERE id = ?1";
        run_sql(&ctx, later, send).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saves).await.0, "pending", "{no_header_search}");
        put(&mock, "E-uploaded-1", Value::Null);
        let now = "UPDATE pending_actions SET not_before = 0 WHERE id = ?1";
        run_sql(&ctx, now, saves).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saves).await.0, "done", "{no_header_search}");
        assert_eq!(action(&ctx, send).await.0, "pending", "{no_header_search}");
        assert!(!in_doubt(&ctx, draft).await, "{no_header_search}");
        assert_eq!(there(&mock), ["E-uploaded-2"], "{no_header_search}");
        mock.task.abort();
    }
}

/// Another app replaces the Email of a draft and sends that while the draft is
/// saved here, which the server's search doesn't show. No send waits, so the
/// draft gets a Message-ID of its own.
#[tokio::test]
async fn a_draft_replaced_during_its_save_becomes_one_of_its_own() {
    let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap {
        replaced_meanwhile: Some("E2"),
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(there(&mock), ["E-uploaded-2", "E2"]);
    assert_eq!(here(&ctx).await, emails(&["E-uploaded-2"]));
    let id = message_id_of(&ctx, draft).await;
    assert_ne!(id.as_deref(), Some("plans@mail.example"));
    mock.task.abort();
}

/// Another app files the message it sent as a new Email and deletes the draft,
/// while the text here is a newer one. Whether that is saved first or sent at
/// once, the send asks, and the draft goes out when it's sent again. A draft that
/// was only deleted there goes out without a question, and so does one where the
/// server can't show what became of it.
#[tokio::test]
async fn a_draft_sent_elsewhere_as_a_new_email_asks_before_it_goes_out() {
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    for saved in [true, false] {
        for (known, asks) in [
            ("here", true),
            ("on the server", true),
            ("nowhere", false),
            ("deleted", false),
        ] {
            let case = format!("saved: {saved}, known: {known}");
            let change = json!({"created": ["E2"], "updated": [], "destroyed": ["E1"]});
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1"), plans_draft("E2")],
                places: draft_e1(),
                changes: Some(change),
                imported: Some(Arc::default()),
                no_header_search: known == "here" || known == "nowhere",
                ..MockJmap::default()
            })
            .await;
            written_since(&ctx, draft).await;
            put(&mock, "E1", Value::Null);
            let out = if known == "deleted" {
                Value::Null
            } else {
                sent.clone()
            };
            put(&mock, "E2", out);
            if saved {
                let saves = save(&ctx, draft).await;
                if known == "here" {
                    sync_again(&ctx, &config, &mock).await;
                }
                run_due(&ctx, &config, &mock).await;
                assert_eq!(action(&ctx, saves).await.0, "done", "{case}");
                let id = message_id_of(&ctx, draft).await;
                assert_eq!(id.as_deref() == Some("plans@mail.example"), asks, "{case}");
            }
            let first = send_of(&ctx, draft, json!({})).await;
            if !saved && known == "here" {
                sync_again(&ctx, &config, &mock).await;
            }
            run_due(&ctx, &config, &mock).await;
            let (state, _, payload) = action(&ctx, first).await;
            if !asks {
                assert_eq!(state, "done", "{case}");
                assert_eq!(submitted(&mock).len(), 1, "{case}");
                mock.task.abort();
                continue;
            }
            assert_eq!(
                (state.as_str(), &payload["uncertain"]),
                ("failed", &json!(true)),
                "{case}"
            );
            assert!(submitted(&mock).is_empty(), "{case}");
            assert!(is_draft(&ctx, draft).await, "{case}");
            assert!(
                here(&ctx).await.contains(&Some("E2".to_owned())),
                "what went out shows here, {case}"
            );
            let again = send_of(&ctx, draft, json!({})).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, again).await.0, "done", "{case}");
            let ours = submitted(&mock);
            assert_eq!(ours.len(), 1, "{case}: {ours:?}");
            assert_eq!(
                there(&mock),
                [ours[0].as_str().unwrap(), "E2"],
                "nothing else is left, {case}"
            );
            mock.task.abort();
        }
    }
}

/// The server takes only one Email with a Message-ID, and has the message that
/// went out. The draft goes up with one of its own then, and no send of it asks.
#[tokio::test]
async fn a_server_that_takes_one_email_per_message_gets_a_draft_sent_elsewhere() {
    for synced in [true, false] {
        let change = json!({"created": ["E2"], "updated": [], "destroyed": ["E1"]});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1"), plans_draft("E2")],
            places: draft_e1(),
            changes: Some(change),
            imported: Some(Arc::default()),
            one_per_message: true,
            ..MockJmap::default()
        })
        .await;
        written_since(&ctx, draft).await;
        put(&mock, "E1", Value::Null);
        let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
        put(&mock, "E2", sent);
        let saves = save(&ctx, draft).await;
        if synced {
            sync_again(&ctx, &config, &mock).await;
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saves).await.0, "done", "synced: {synced}");
        let up = there(&mock);
        assert_eq!(up.len(), 2, "synced: {synced}, {up:?}");
        assert_eq!(here(&ctx).await, emails(&[&up[0], "E2"]), "{synced}");
        let id = message_id_of(&ctx, draft).await;
        assert_ne!(id.as_deref(), Some("plans@mail.example"), "{synced}");
        let send = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, send).await.0, "done", "synced: {synced}");
        mock.task.abort();
    }
}

/// Another app files the message it sent as a new Email and deletes the draft,
/// which is open here with nothing saved since. The sync deletes it here too, and
/// whoever has it open still knows its Message-ID.
#[tokio::test]
async fn an_open_draft_that_a_sync_deletes_leaves_its_message_id() {
    for full in [false, true] {
        for open in [true, false] {
            let change = json!({"created": ["E2"], "updated": [], "destroyed": ["E1"]});
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1"), plans_draft("E2")],
                places: draft_e1(),
                changes: (!full).then_some(change),
                ..MockJmap::default()
            })
            .await;
            let staging = ctx.paths.draft_attachments_dir();
            let hold = open.then(|| ctx.open_drafts.hold(draft, staging));
            put(&mock, "E1", Value::Null);
            let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
            put(&mock, "E2", sent);
            if full {
                run_sync(&ctx, &config, &mock.connected).await.unwrap();
            } else {
                sync_again(&ctx, &config, &mock).await;
            }
            let case = format!("full: {full}, open: {open}");
            assert_eq!(here(&ctx).await, emails(&["E2"]), "{case}");
            let known = ctx.open_drafts.gone(draft);
            let known = known.as_deref() == Some("plans@mail.example");
            assert_eq!(known, open, "{case}");
            drop(hold);
            assert_eq!(ctx.open_drafts.gone(draft), None, "{case}");
            mock.task.abort();
        }
    }
}

/// The save removed the version before itself, so that one never went out, and
/// a message that did is the text here.
#[tokio::test]
async fn a_save_of_a_scheduled_draft_leaves_no_doubt() {
    for one_per_message in [false, true] {
        let (_dir, ctx, config, mock, draft, save) = with_save(MockJmap {
            one_per_message,
            ..MockJmap::default()
        })
        .await;
        let send = send_of(&ctx, draft, json!({"scheduled": true})).await;
        let later = "UPDATE pending_actions SET not_before = 99999999999999 WHERE id = ?1";
        run_sql(&ctx, later, send).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, save).await.0, "done", "{one_per_message}");
        assert_eq!(destroyed(&mock), [json!("E1")], "{one_per_message}");
        assert!(!in_doubt(&ctx, draft).await, "{one_per_message}");
        mock.task.abort();
    }
}

/// The save of the newest text failed for good, so the server's draft isn't
/// what goes out.
#[tokio::test]
async fn a_send_that_checks_first_sends_the_newest_text() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        imported: Some(Arc::default()),
        ..MockJmap::default()
    })
    .await;
    written_since(&ctx, draft).await;
    let send = send_of(&ctx, draft, json!({"scheduled": true, "checkFirst": true})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(submitted(&mock), ["E-uploaded-1"]);
    assert_eq!(there(&mock), ["E-uploaded-1"]);
    mock.task.abort();
}

/// Another device sent the message before its text changed here. The send asks
/// about that, and the newer text stays a draft.
#[tokio::test]
async fn a_send_that_checks_first_asks_about_a_text_changed_since() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        imported: Some(Arc::default()),
        ..MockJmap::default()
    })
    .await;
    written_since(&ctx, draft).await;
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    put(&mock, "E1", sent);
    let send = send_of(&ctx, draft, json!({"scheduled": true, "checkFirst": true})).await;
    run_due(&ctx, &config, &mock).await;
    let (state, _, payload) = action(&ctx, send).await;
    assert_eq!(
        (state.as_str(), &payload["uncertain"]),
        ("failed", &json!(true))
    );
    assert!(submitted(&mock).is_empty());
    assert_eq!(there(&mock), ["E1"]);
    assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())]);
    assert!(is_draft(&ctx, draft).await);
    mock.task.abort();
}

/// The other app's text has the Message-ID of the one that went out. It isn't
/// taken for sent: its send asks first, and then it goes out.
#[tokio::test]
async fn a_draft_with_the_message_id_of_a_sent_one_goes_out_too() {
    let (_dir, ctx, config, mock, _, _) =
        sent_beside_another_apps_text(json!({"scheduled": true}), false).await;
    sync_again(&ctx, &config, &mock).await;
    let theirs = shown(&ctx).await.0[1].0;
    let first = send_of(&ctx, theirs, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    let (state, _, payload) = action(&ctx, first).await;
    assert_eq!(
        (state.as_str(), &payload["uncertain"]),
        ("failed", &json!(true))
    );
    assert!(is_draft(&ctx, theirs).await);
    assert_eq!(submitted(&mock), ["E-uploaded-1"]);
    let again = send_of(&ctx, theirs, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, again).await.0, "done");
    assert_eq!(submitted(&mock), ["E-uploaded-1", "E-uploaded-2"]);
    assert_eq!(there(&mock), ["E-uploaded-1", "E-uploaded-2"]);
    mock.task.abort();
}

/// A draft goes back to the Email it had before, which a sync has added as a
/// message of its own since. That message stays.
#[tokio::test]
async fn a_message_added_meanwhile_stays_when_a_draft_goes_back() {
    let (_dir, ctx, _config, mock, draft, _) = with_copy(MockJmap::default()).await;
    let new = "UPDATE messages SET jmap_id = 'E2' WHERE id = ?1";
    run_sql(&ctx, new, draft).await;
    drafts::take_back(&ctx, &mock.connected, draft, "E2", "E1".to_owned())
        .await
        .unwrap();
    assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())]);
    mock.task.abort();
}

/// Another Email with the draft's Message-ID, `email` in the mailbox `role`,
/// as an earlier try to send left it. It is as the server's `copy` is, or with
/// another text.
async fn one_more(
    (ctx, mock): (&SyncCtx, &Mock),
    copy: i64,
    email: &'static str,
    role: &str,
    same: bool,
) -> i64 {
    let role = role.to_owned();
    let mut raw = mock.originals.lock().unwrap()["blob-E1"].clone();
    if !same {
        assert!(raw.contains("Lunch at"));
        raw = raw.replace("Lunch at", "Dinner at");
    }
    let stored = store_copy(mock, email, raw.into_bytes());
    let added = ctx.db.write(move |conn| {
        let folder = match repo::folders::by_role(conn, 1, &role)? {
            Some(folder) => folder.id,
            None => repo::folders::upsert(conn, 1, "Trash", Some("/"), Some(&role))?,
        };
        conn.execute(
            "INSERT INTO threads (account_id, jmap_id, subject_norm, last_message_at)
             VALUES (1, 't-' || ?1, 'plans', 1)",
            [email],
        )?;
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                   from_addr, to_json, bcc_json, date, internal_date, is_read,
                                   is_draft, jmap_id)
             SELECT ?2, account_id, ?3, message_id, subject, from_addr, to_json, bcc_json, date,
                    date, 1, 1, ?4
             FROM messages WHERE id = ?1",
            params![copy, conn.last_insert_rowid(), folder, email],
        )?;
        let id = conn.last_insert_rowid();
        stored(conn, id)?;
        Ok(id)
    });
    added.await.unwrap()
}

/// A profile that was stuck for a while has a copy from each try to send. The
/// equal ones become one, also when the one saved or sent is one that the
/// server has. The others stay, one in Trash too, and can be saved and sent.
#[tokio::test]
async fn of_many_copies_the_equal_ones_become_one() {
    for sends in [false, true] {
        for from_copy in [false, true] {
            let case = format!("sends: {sends}, from the copy: {from_copy}");
            let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap {
                emails: ["E2", "E3", "E4"].map(plans_draft).to_vec(),
                ..MockJmap::default()
            })
            .await;
            let other = one_more((&ctx, &mock), copy, "E2", roles::DRAFTS, false).await;
            let equal = one_more((&ctx, &mock), copy, "E3", roles::DRAFTS, true).await;
            one_more((&ctx, &mock), copy, "E4", roles::TRASH, true).await;
            put(&mock, "E2", draft_in("drafts-remote"));
            put(&mock, "E3", draft_in("drafts-remote"));
            put(&mock, "E4", draft_in("trash-remote"));

            let first = queue(&ctx, sends, if from_copy { equal } else { draft }).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, first).await.0, "done", "{case}");
            assert_eq!(there(&mock), ["E-uploaded-1", "E2", "E4"], "{case}");
            let left = match from_copy {
                true => ["E2", "E-uploaded-1", "E4"],
                false => ["E-uploaded-1", "E2", "E4"],
            };
            assert_eq!(here(&ctx).await, emails(&left), "{case}");

            let mut second = queue(&ctx, sends, other).await;
            run_due(&ctx, &config, &mock).await;
            if sends {
                assert_eq!(action(&ctx, second).await.0, "failed", "{case}");
                assert_eq!(submitted(&mock), ["E-uploaded-1"], "{case}");
                second = queue(&ctx, sends, other).await;
                run_due(&ctx, &config, &mock).await;
                assert_eq!(submitted(&mock), ["E-uploaded-1", "E-uploaded-2"], "{case}");
            }
            assert_eq!(action(&ctx, second).await.0, "done", "{case}");
            assert_eq!(
                there(&mock),
                ["E-uploaded-1", "E-uploaded-2", "E4"],
                "{case}"
            );
            mock.task.abort();
        }
    }
}

/// A draft whose save was interrupted, and that was then written on with
/// another device: the version `E-uploaded-1` that the save made is gone, as
/// is `E1`, and the server has that device's, `E3`. With `sends` it was a send.
async fn written_on_elsewhere(
    server: MockJmap,
    sends: bool,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock, i64, i64) {
    let places = draft_e1();
    places.lock().unwrap().insert("E3".to_owned(), Value::Null);
    let (dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1"), plans_draft("E3")],
        places,
        imported: Some(Arc::default()),
        lose_import: Arc::new(AtomicBool::new(true)),
        ..server
    })
    .await;
    let stopped = queue(&ctx, sends, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock), ["E-uploaded-1", "E1"]);
    put(&mock, "E1", Value::Null);
    put(&mock, "E-uploaded-1", Value::Null);
    put(&mock, "E3", draft_in("drafts-remote"));
    (dir, ctx, config, mock, draft, stopped)
}

/// What another device wrote after an interrupted save stays, whether the next
/// try or a sync finds it first. The draft here goes up beside it.
#[tokio::test]
async fn a_text_written_elsewhere_after_an_interrupted_save_stays() {
    for sends in [false, true] {
        for synced in [false, true] {
            let case = format!("sends: {sends}, synced: {synced}");
            let new = json!({"created": ["E3"], "updated": [], "destroyed": []});
            let server = MockJmap {
                changes: synced.then_some(new),
                ..MockJmap::default()
            };
            let (_dir, ctx, config, mock, _, stopped) = written_on_elsewhere(server, sends).await;
            if synced {
                sync_again(&ctx, &config, &mock).await;
                let shown = here(&ctx).await;
                assert_eq!(shown.len(), 2, "{case}");
                assert_eq!(shown[1].as_deref(), Some("E3"), "{case}");
            }
            try_all_again(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, stopped).await.0, "done", "{case}");
            // A save goes up again with a Message-ID of its own.
            let ours = if sends {
                "E-uploaded-2"
            } else {
                "E-uploaded-3"
            };
            assert_eq!(there(&mock), [ours, "E3"], "{case}");
            assert_eq!(here(&ctx).await[0].as_deref(), Some(ours), "{case}");
            let sent: &[&str] = if sends { &["E-uploaded-2"] } else { &[] };
            assert_eq!(submitted(&mock), sent, "{case}");
            mock.task.abort();
        }
    }
}

/// Run a sync that asks what changed since the mail that the server started
/// with.
async fn sync_again(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
    let stands = ctx.db.write(|conn| {
        let sql = "UPDATE jmap_sync_state SET email_state = 'state-0'";
        Ok(conn.execute(sql, [])?)
    });
    stands.await.unwrap();
    run_sync(ctx, config, &mock.connected).await.unwrap();
}

/// Another device saves the draft while the next try is on its way, which the
/// server refuses then for the state it names. That device's text stays.
#[tokio::test]
async fn a_text_written_elsewhere_during_an_import_stays() {
    let late = Arc::new(AtomicBool::new(false));
    let (_dir, ctx, config, mock, _, save) = with_save(MockJmap {
        lose_import: Arc::new(AtomicBool::new(true)),
        late_import: Arc::clone(&late),
        late_is_anothers: true,
        ..MockJmap::default()
    })
    .await;
    run_due(&ctx, &config, &mock).await;
    late.store(true, Ordering::SeqCst);
    try_all_again(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, save).await.0, "done");
    assert_eq!(there(&mock), ["E-late", "E-uploaded-2"]);
    assert_eq!(here(&ctx).await, [Some("E-uploaded-2".to_owned())]);
    mock.task.abort();
}

/// Queue the deletion of the draft as `Core::delete_draft` does it.
pub(super) async fn delete_here(ctx: &SyncCtx, draft: i64) {
    let deleted = ctx.db.write(move |conn| {
        conn.execute(
            "UPDATE pending_actions SET state = 'cancelled' WHERE state = 'pending'",
            [],
        )?;
        let noted = repo::draft_versions::noted_imports(conn, draft)?;
        let row = repo::messages::get_row(conn, draft)?.unwrap();
        let left = Some((row.message_id.as_deref().unwrap(), noted.as_slice()));
        repo::draft_versions::remove(conn, 1, None, row.jmap_id.as_deref(), left)?;
        repo::messages::delete(conn, draft)
    });
    deleted.await.unwrap();
}

/// Deleting the draft here leaves what another device wrote, and a sync shows
/// that, also while the deletion waits.
#[tokio::test]
async fn a_text_written_elsewhere_stays_when_the_draft_is_deleted() {
    for synced in [false, true] {
        let new = json!({"created": ["E3"], "updated": [], "destroyed": []});
        let server = MockJmap {
            changes: Some(new),
            ..MockJmap::default()
        };
        let (_dir, ctx, config, mock, draft, _) = written_on_elsewhere(server, false).await;
        delete_here(&ctx, draft).await;
        if synced {
            sync_again(&ctx, &config, &mock).await;
            assert_eq!(here(&ctx).await, [Some("E3".to_owned())]);
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(there(&mock), ["E3"], "synced: {synced}");
        mock.task.abort();
    }
}

/// Two saves were interrupted, and another device added a text of its own. The
/// next save or send takes the place of both, and the deletion removes both.
/// The other text stays.
#[tokio::test]
async fn only_what_interrupted_saves_left_goes() {
    for next in ["save", "send", "delete"] {
        let ours = |id: &str, at: &str| {
            let mut email = plans_draft(id);
            email["receivedAt"] = json!(at);
            email
        };
        let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap {
            emails: vec![
                ours("E2", "2026-10-08T12:01:00Z"),
                ours("E3", "2026-10-08T12:02:00Z"),
            ],
            ..MockJmap::default()
        })
        .await;
        put(&mock, "E2", draft_in("drafts-remote"));
        put(&mock, "E3", draft_in("drafts-remote"));
        run_sql(&ctx, "DELETE FROM messages WHERE id = ?1", copy).await;
        for minute in [1, 2] {
            let stopped = save(&ctx, draft).await;
            let noted = ctx.db.write(move |conn| {
                assert!(repo::actions::try_claim(conn, stopped)?);
                let noon = 1_791_460_800;
                repo::draft_versions::note_import(conn, stopped, noon + minute * 60)?;
                repo::actions::set_state(conn, stopped, "cancelled", None)
            });
            noted.await.unwrap();
        }
        if next == "delete" {
            delete_here(&ctx, draft).await;
        } else {
            queue(&ctx, next == "send", draft).await;
        }
        run_due(&ctx, &config, &mock).await;
        let left: &[&str] = match next {
            "delete" => &["E1"],
            _ => &["E-uploaded-1", "E1"],
        };
        assert_eq!(there(&mock), left, "{next}");
        mock.task.abort();
    }
}

/// Another device sent the version that an interrupted send here had left.
/// The next try doesn't send it again.
#[tokio::test]
async fn what_an_interrupted_send_left_is_not_sent_twice() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        imported: Some(Arc::default()),
        lose_import: Arc::new(AtomicBool::new(true)),
        ..MockJmap::default()
    })
    .await;
    let send = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    put(&mock, "E-uploaded-1", sent);
    try_all_again(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "failed");
    assert!(submitted(&mock).is_empty());
    assert_eq!(there(&mock), ["E-uploaded-1", "E1"]);
    mock.task.abort();
}

/// The draft was changed here and its save failed for good, and then another
/// device replaced the version on the server. The text here isn't on the
/// server, so it stays, as a draft of its own beside that device's. One that
/// is as the server had it goes with that version.
#[tokio::test]
async fn a_text_that_is_only_here_stays_when_its_version_goes() {
    for (changed, full) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("changed: {changed}, full sync: {full}");
        let change = json!({"created": ["E3"], "updated": [], "destroyed": ["E1"]});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1"), plans_draft("E3")],
            changes: (!full).then_some(change),
            places: draft_e1(),
            ..MockJmap::default()
        })
        .await;
        let written = ctx.db.write(move |conn| {
            repo::messages::store_body(conn, draft, Some("Lunch?"), None, None, false, None)?;
            conn.execute("UPDATE messages SET internal_date = date", [])?;
            Ok(())
        });
        written.await.unwrap();
        if changed {
            let newer = "UPDATE messages SET subject = 'Newer plans', date = 2 WHERE id = ?1";
            run_sql(&ctx, newer, draft).await;
            let failed = save(&ctx, draft).await;
            let refused = ctx.db.write(move |conn| {
                repo::actions::set_state(conn, failed, "failed", Some("the server refused it"))
            });
            refused.await.unwrap();
        }
        put(&mock, "E1", Value::Null);
        put(&mock, "E3", draft_in("drafts-remote"));
        if full {
            run_sync(&ctx, &config, &mock.connected).await.unwrap();
        } else {
            sync_again(&ctx, &config, &mock).await;
        }
        let theirs = Some("E3".to_owned());
        let left = match changed {
            true => vec![None, theirs],
            false => vec![theirs],
        };
        assert_eq!(here(&ctx).await, left, "{case}");
        if changed {
            let subject = ctx
                .db
                .read(move |conn| Ok(repo::messages::get_row(conn, draft)?.unwrap().subject));
            assert_eq!(subject.await.unwrap(), "Newer plans");
        }
        mock.task.abort();
    }
}

/// The draft was saved, and before a sync came by, another device deleted that
/// version. The draft goes here too, unless it was changed here after the save.
#[tokio::test]
async fn a_saved_draft_that_is_deleted_elsewhere_goes() {
    for (changed, full) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("changed: {changed}, full sync: {full}");
        let change = json!({"created": [], "updated": [], "destroyed": ["E1", "E-uploaded-1"]});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            changes: (!full).then_some(change),
            places: draft_e1(),
            ..MockJmap::default()
        })
        .await;
        let written = ctx.db.write(move |conn| {
            repo::messages::store_body(conn, draft, Some("Lunch?"), None, None, false, None)?;
            Ok(())
        });
        written.await.unwrap();
        let newer = "UPDATE messages SET date = 5000 WHERE id = ?1";
        run_sql(&ctx, newer, draft).await;
        let saved = save(&ctx, draft).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saved).await.0, "done", "{case}");
        assert_eq!(here(&ctx).await, [Some("E-uploaded-1".to_owned())]);
        if changed {
            run_sql(&ctx, "UPDATE messages SET date = 6000 WHERE id = ?1", draft).await;
        }
        for gone in ["E1", "E-uploaded-1"] {
            put(&mock, gone, Value::Null);
        }
        if full {
            run_sync(&ctx, &config, &mock.connected).await.unwrap();
        } else {
            sync_again(&ctx, &config, &mock).await;
        }
        let left: &[Option<String>] = if changed { &[None] } else { &[] };
        assert_eq!(here(&ctx).await, left, "{case}");
        mock.task.abort();
    }
}

/// A sync has added the user's version of an agent's draft as a message of its
/// own, so the agent's goes (#1127).
#[tokio::test]
async fn an_agents_draft_goes_when_the_users_version_is_here() {
    let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
    let agents = ctx
        .db
        .write(move |conn| repo::agent_drafts::record(conn, draft, "Test agent"));
    agents.await.unwrap();
    let dropped = drafts::take_users(&ctx, &config, &mock.connected, draft, None);
    assert!(dropped.await.unwrap());
    let (messages, threads) = shown(&ctx).await;
    assert_eq!(messages.len(), 1);
    assert_eq!((messages[0].0, threads), (copy, 1));
    mock.task.abort();
}

/// The draft was changed here and its save failed for good. Another device
/// then stars and moves the version on the server, which has the old text: the
/// draft here takes the star and the folder alone (#1632). When that version
/// goes out, it becomes a message of its own, and the draft stays one.
#[tokio::test]
async fn a_change_elsewhere_leaves_the_text_that_is_only_here() {
    let starred = json!({"$draft": true, "$seen": true, "$flagged": true});
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    for (place, goes_out) in [
        (
            json!({"mailboxIds": {"inbox-remote": true}, "keywords": starred}),
            false,
        ),
        (sent, true),
        (waiting(), true),
    ] {
        for changed in [false, true] {
            let case = format!("{place}, changed: {changed}");
            let change = json!({"created": [], "updated": ["E1"], "destroyed": []});
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1")],
                changes: Some(change),
                places: draft_e1(),
                ..MockJmap::default()
            })
            .await;
            let written = ctx.db.write(move |conn| {
                repo::messages::store_body(conn, draft, Some("Lunch?"), None, None, false, None)?;
                conn.execute("UPDATE messages SET internal_date = date", [])?;
                if changed {
                    conn.execute("UPDATE messages SET subject = 'Newer plans', date = 2", [])?;
                }
                Ok(())
            });
            written.await.unwrap();
            put(&mock, "E1", place.clone());
            sync_again(&ctx, &config, &mock).await;
            let rows = ctx.db.read(|conn| {
                let mut rows = conn.prepare(
                    "SELECT m.id, m.jmap_id, m.subject, m.is_draft, m.is_starred, f.role
                     FROM messages m JOIN folders f ON f.id = m.folder_id ORDER BY m.id",
                )?;
                let rows = rows.query_map([], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, bool>(4)?,
                        row.get::<_, String>(5)?,
                    ))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            });
            let rows = rows.await.unwrap();
            let email = Some("E1".to_owned());
            let (id, linked, subject, is_draft, is_starred, role) = &rows[0];
            assert_eq!(*id, draft, "{case}");
            if !changed {
                assert_eq!(rows.len(), 1, "{case}");
                assert_eq!(
                    (linked, subject.as_str()),
                    (&email, "Conversation"),
                    "{case}"
                );
            } else if goes_out {
                assert_eq!(rows.len(), 2, "{case}");
                assert_eq!((linked, subject.as_str()), (&None, "Newer plans"), "{case}");
                assert!(*is_draft && role == roles::DRAFTS, "{case}");
                assert_eq!(
                    (&rows[1].1, rows[1].2.as_str()),
                    (&email, "Conversation"),
                    "{case}"
                );
            } else {
                assert_eq!(rows.len(), 1, "{case}");
                assert_eq!(
                    (linked, subject.as_str()),
                    (&email, "Newer plans"),
                    "{case}"
                );
                assert!(*is_draft && *is_starred && role == roles::INBOX, "{case}");
            }
            mock.task.abort();
        }
    }
}

/// The draft stays beside its version that another app scheduled, whether the
/// server still marks that one as a draft or not. Sent from here, also after a
/// save, it ends with the question, and goes out when it's sent again.
#[tokio::test]
async fn a_draft_beside_its_scheduled_version_asks_before_it_goes_out() {
    let marked = json!({"mailboxIds": {"scheduled-remote": true}, "keywords": {"$draft": true}});
    for place in [waiting(), marked] {
        for saved in [false, true] {
            let case = format!("{place}, saved: {saved}");
            let change = json!({"created": [], "updated": ["E1"], "destroyed": []});
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1")],
                changes: Some(change),
                places: draft_e1(),
                imported: Some(Arc::default()),
                no_header_search: true,
                ..MockJmap::default()
            })
            .await;
            written_since(&ctx, draft).await;
            put(&mock, "E1", place.clone());
            sync_again(&ctx, &config, &mock).await;
            assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())], "{case}");
            if saved {
                let save = save(&ctx, draft).await;
                run_due(&ctx, &config, &mock).await;
                assert_eq!(action(&ctx, save).await.0, "done", "{case}");
            }
            let first = send_of(&ctx, draft, json!({})).await;
            run_due(&ctx, &config, &mock).await;
            let (state, _, payload) = action(&ctx, first).await;
            assert_eq!(
                (state.as_str(), &payload["uncertain"]),
                ("failed", &json!(true)),
                "{case}"
            );
            assert!(submitted(&mock).is_empty(), "{case}");
            let again = send_of(&ctx, draft, json!({})).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, again).await.0, "done", "{case}");
            let new = if saved {
                "E-uploaded-2"
            } else {
                "E-uploaded-1"
            };
            assert_eq!(submitted(&mock), [new], "{case}");
            assert_eq!(there(&mock), [new, "E1"], "{case}");
            mock.task.abort();
        }
    }
}

/// Another device sent the draft before the send here, while that uploads its
/// own version, or after an upload whose answer was lost. A sync may read that
/// while the send waits. As the server had it, the draft counts as sent. A text
/// that was changed here since isn't out: the send asks, the draft stays with
/// its text beside the sent message, and goes out when it's sent again.
#[tokio::test]
async fn a_changed_draft_that_another_device_sent_asks_first() {
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    for when in ["before", "synced", "meanwhile", "after a lost answer"] {
        for changed in [false, true] {
            let case = format!("{when}, changed: {changed}");
            let lost = when == "after a lost answer";
            let change = json!({"created": [], "updated": ["E1"], "destroyed": []});
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1")],
                changes: Some(change),
                places: draft_e1(),
                imported: Some(Arc::default()),
                no_header_search: true,
                sent_meanwhile: (when == "meanwhile").then_some("E1"),
                lose_import: Arc::new(AtomicBool::new(lost)),
                ..MockJmap::default()
            })
            .await;
            if changed {
                written_since(&ctx, draft).await;
            }
            let first = send_of(&ctx, draft, json!({})).await;
            if when == "before" || when == "synced" {
                put(&mock, "E1", sent.clone());
            }
            if when == "synced" {
                sync_again(&ctx, &config, &mock).await;
            }
            run_due(&ctx, &config, &mock).await;
            if lost {
                assert_eq!(action(&ctx, first).await.0, "pending", "{case}");
                put(&mock, "E1", sent.clone());
                try_all_again(&ctx, &config, &mock).await;
            }
            let (state, _, payload) = action(&ctx, first).await;
            assert!(submitted(&mock).is_empty(), "{case}");
            assert_eq!(there(&mock), ["E1"], "{case}");
            if !changed {
                assert_eq!(state, "done", "{case}");
                assert_eq!(here(&ctx).await, emails(&["E1"]), "{case}");
                mock.task.abort();
                continue;
            }
            assert_eq!(
                (state.as_str(), &payload["uncertain"]),
                ("failed", &json!(true)),
                "{case}"
            );
            assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())], "{case}");
            let theirs = shown(&ctx).await.0[1].0;
            let role = folder_role_of(&ctx, theirs).await;
            assert_eq!(role.as_deref(), Some(roles::SENT), "{case}");
            assert!(is_draft(&ctx, draft).await, "{case}");
            assert_eq!(shown(&ctx).await.0[0].2, "Newer plans", "{case}");
            let again = send_of(&ctx, draft, json!({})).await;
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, again).await.0, "done", "{case}");
            assert_eq!(submitted(&mock), ["E-uploaded-2"], "{case}");
            assert_eq!(there(&mock), ["E-uploaded-2", "E1"], "{case}");
            mock.task.abort();
        }
    }
}

/// Another device sent the draft while a save of a newer text waits here. The
/// draft goes on as a new version, and the sent message shows in Sent, so a
/// send of the draft asks first.
#[tokio::test]
async fn a_draft_saved_after_another_device_sent_it_asks_before_it_goes_out() {
    for synced in [true, false] {
        let change = json!({"created": [], "updated": ["E1"], "destroyed": []});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1")],
            changes: Some(change),
            places: draft_e1(),
            imported: Some(Arc::default()),
            no_header_search: true,
            sent_meanwhile: (!synced).then_some("E1"),
            ..MockJmap::default()
        })
        .await;
        written_since(&ctx, draft).await;
        let saved = save(&ctx, draft).await;
        if synced {
            let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
            put(&mock, "E1", sent);
            sync_again(&ctx, &config, &mock).await;
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saved).await.0, "done", "synced: {synced}");
        assert_eq!(here(&ctx).await, emails(&["E-uploaded-1", "E1"]));
        let theirs = shown(&ctx).await.0[1].0;
        let role = folder_role_of(&ctx, theirs).await;
        assert_eq!(role.as_deref(), Some(roles::SENT), "synced: {synced}");

        let first = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        let (state, _, payload) = action(&ctx, first).await;
        assert_eq!(
            (state.as_str(), &payload["uncertain"]),
            ("failed", &json!(true)),
            "synced: {synced}"
        );
        assert!(submitted(&mock).is_empty(), "synced: {synced}");
        let again = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, again).await.0, "done", "synced: {synced}");
        assert_eq!(submitted(&mock), ["E-uploaded-2"], "synced: {synced}");
        mock.task.abort();
    }
}

/// The draft is deleted here after another device sent it, which no sync has
/// told of yet. The sent message shows here.
#[tokio::test]
async fn a_draft_deleted_after_another_device_sent_it_shows_as_sent() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        ..MockJmap::default()
    })
    .await;
    let sent = json!({"mailboxIds": {"sent-remote": true}, "keywords": {"$seen": true}});
    put(&mock, "E1", sent);
    delete_here(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock), ["E1"]);
    assert_eq!(here(&ctx).await, emails(&["E1"]));
    mock.task.abort();
}

/// Have the draft hold a text that was changed since its version on the server.
async fn written_since(ctx: &SyncCtx, draft: i64) {
    let written = ctx.db.write(move |conn| {
        repo::messages::store_body(conn, draft, Some("Lunch?"), None, None, false, None)?;
        let sql = "UPDATE messages SET internal_date = date, subject = 'Newer plans', date = 2
                   WHERE id = ?1";
        conn.execute(sql, [draft])?;
        Ok(())
    });
    written.await.unwrap();
}

/// A draft goes back to the version it had before, and the text here is on the
/// server no more. It stays when that version goes. An agent's goes with it.
#[tokio::test]
async fn a_draft_that_went_back_stays_when_its_version_goes() {
    for agents in [false, true] {
        let change = json!({"created": [], "updated": [], "destroyed": ["E1", "E2"]});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            changes: Some(change),
            places: draft_e1(),
            ..MockJmap::default()
        })
        .await;
        let saved = ctx.db.write(move |conn| {
            repo::messages::store_body(conn, draft, Some("Lunch?"), None, None, false, None)?;
            conn.execute(
                "UPDATE messages SET internal_date = date, jmap_id = 'E2'",
                [],
            )?;
            if agents {
                conn.execute(
                    "INSERT INTO agent_drafts (draft_id, agent, saved_at)
                     SELECT id, 'agent', date FROM messages",
                    [],
                )?;
            }
            Ok(())
        });
        saved.await.unwrap();
        drafts::take_back(&ctx, &mock.connected, draft, "E2", "E1".to_owned())
            .await
            .unwrap();
        put(&mock, "E1", Value::Null);
        sync_again(&ctx, &config, &mock).await;
        let left: &[Option<String>] = if agents { &[] } else { &[None] };
        assert_eq!(here(&ctx).await, left, "agents: {agents}");
        mock.task.abort();
    }
}

/// Another app scheduled the draft itself, and left it marked as a draft. Each
/// send here fails at once and says so, and the draft keeps its Message-ID.
/// Once that was called off, a send goes out.
#[tokio::test]
async fn a_draft_scheduled_in_another_app_is_not_sent_as_well() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap::default()).await;
    let keywords = json!({"$draft": true, "$seen": true});
    let place = json!({"mailboxIds": {"scheduled-remote": true}, "keywords": keywords});
    put(&mock, "E1", place);
    mock.submissions.lock().unwrap().push(json!({
        "id": "S1", "emailId": "E1", "identityId": "I1", "undoStatus": "pending",
        "sendAt": "2099-01-01T08:00:00Z"
    }));
    for _ in 0..2 {
        let send = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        let (state, _, payload) = action(&ctx, send).await;
        assert_eq!(state, "failed");
        assert_ne!(payload["uncertain"], json!(true));
        let kept = ctx.db.read(move |conn| {
            let sql = "SELECT a.last_error, m.message_id
                       FROM pending_actions a JOIN messages m ON m.id = a.message_id
                       WHERE a.id = ?1";
            let kept = conn.query_row(sql, [send], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            Ok(kept)
        });
        let (said, message_id) = kept.await.unwrap();
        assert_eq!(said, CoreError::ScheduledElsewhere.to_string());
        assert_eq!(message_id, "plans@mail.example");
        assert_eq!(submitted(&mock).len(), 1);
        assert_eq!(there(&mock), ["E1"]);
    }
    mock.submissions.lock().unwrap()[0]["undoStatus"] = json!("canceled");
    let send = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "done");
    assert_eq!(submitted(&mock).len(), 2);
    mock.task.abort();
}

/// The draft that another app scheduled went out, and the server still has it
/// in Scheduled. It counts as sent: a send here submits nothing, and asks when
/// the text changed since. A save leaves it there.
#[tokio::test]
async fn a_draft_that_went_out_from_scheduled_counts_as_sent() {
    let marked = json!({"mailboxIds": {"scheduled-remote": true}, "keywords": {"$draft": true}});
    for (status, at) in [
        ("final", "2099-01-01T08:00:00Z"),
        ("pending", "2020-01-01T08:00:00Z"),
    ] {
        for (sends, changed) in [(true, false), (true, true), (false, true)] {
            let case = format!("{status}, sends: {sends}, changed: {changed}");
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                emails: vec![plans_draft("E1")],
                places: draft_e1(),
                imported: Some(Arc::default()),
                ..MockJmap::default()
            })
            .await;
            if changed {
                written_since(&ctx, draft).await;
            }
            put(&mock, "E1", marked.clone());
            mock.submissions.lock().unwrap().push(json!({
                "id": "S1", "emailId": "E1", "identityId": "I1", "undoStatus": status,
                "sendAt": at
            }));
            let queued = queue(&ctx, sends, draft).await;
            run_due(&ctx, &config, &mock).await;
            let (state, _, payload) = action(&ctx, queued).await;
            assert_eq!(submitted(&mock), ["E1"], "{case}");
            if sends && changed {
                assert_eq!(
                    (state.as_str(), &payload["uncertain"]),
                    ("failed", &json!(true)),
                    "{case}"
                );
                assert_eq!(there(&mock), ["E1"], "{case}");
                assert_eq!(here(&ctx).await, [None, Some("E1".to_owned())], "{case}");
            } else {
                assert_eq!(state, "done", "{case}");
                let left: &[&str] = if sends {
                    &["E1"]
                } else {
                    &["E-uploaded-1", "E1"]
                };
                assert_eq!(there(&mock), left, "{case}");
                assert_eq!(here(&ctx).await, emails(left), "{case}");
            }
            mock.task.abort();
        }
    }
}

/// Another app schedules the draft's version E1, and the server holds it.
fn schedule_elsewhere(mock: &Mock) {
    put(mock, "E1", waiting());
    mock.submissions.lock().unwrap().push(json!({
        "id": "S1", "emailId": "E1", "identityId": "I1", "undoStatus": "pending",
        "sendAt": "2099-01-01T08:00:00Z"
    }));
}

/// A draft that another app scheduled is saved here, also after a sync came by
/// while the save waited. The scheduled message stays and shows here beside
/// the draft, and a send of the draft asks first.
#[tokio::test]
async fn a_save_leaves_what_another_app_scheduled() {
    for synced in [true, false] {
        let change = json!({"created": [], "updated": ["E1"], "destroyed": []});
        let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
            emails: vec![plans_draft("E1")],
            changes: Some(change),
            places: draft_e1(),
            imported: Some(Arc::default()),
            no_header_search: true,
            ..MockJmap::default()
        })
        .await;
        written_since(&ctx, draft).await;
        let saved = save(&ctx, draft).await;
        schedule_elsewhere(&mock);
        if synced {
            sync_again(&ctx, &config, &mock).await;
        }
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, saved).await.0, "done", "synced: {synced}");
        let both = ["E-uploaded-1", "E1"];
        assert_eq!(there(&mock), both, "synced: {synced}");
        assert_eq!(here(&ctx).await, emails(&both), "synced: {synced}");
        let theirs = shown(&ctx).await.0[1].0;
        let role = folder_role_of(&ctx, theirs).await;
        assert_eq!(role.as_deref(), Some(roles::SCHEDULED), "synced: {synced}");

        let send = send_of(&ctx, draft, json!({})).await;
        run_due(&ctx, &config, &mock).await;
        let (state, _, payload) = action(&ctx, send).await;
        assert_eq!(
            (state.as_str(), &payload["uncertain"]),
            ("failed", &json!(true)),
            "synced: {synced}"
        );
        assert_eq!(submitted(&mock), ["E1"], "synced: {synced}");
        mock.task.abort();
    }
}

/// A server that takes only one Email with a Message-ID refuses the save then.
/// The scheduled message stays there, and the text stays here.
#[tokio::test]
async fn a_refused_save_leaves_what_another_app_scheduled() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        imported: Some(Arc::default()),
        one_per_message: true,
        ..MockJmap::default()
    })
    .await;
    written_since(&ctx, draft).await;
    let saved = save(&ctx, draft).await;
    schedule_elsewhere(&mock);
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock), ["E1"]);
    assert_eq!(action(&ctx, saved).await.0, "pending");
    assert_eq!(shown(&ctx).await.0[0].2, "Newer plans");
    mock.task.abort();
}

/// Deleting the draft here leaves the message that another app scheduled, and
/// it shows here.
#[tokio::test]
async fn a_deletion_leaves_what_another_app_scheduled() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        ..MockJmap::default()
    })
    .await;
    schedule_elsewhere(&mock);
    delete_here(&ctx, draft).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(there(&mock), ["E1"]);
    assert_eq!(here(&ctx).await, emails(&["E1"]));
    let theirs = shown(&ctx).await.0[0].0;
    let role = folder_role_of(&ctx, theirs).await;
    assert_eq!(role.as_deref(), Some(roles::SCHEDULED));
    mock.task.abort();
}

/// A copy that differs only in its Bcc, or in how many files it has, stays
/// without being downloaded at each save.
#[tokio::test]
async fn a_copy_with_another_bcc_or_file_is_not_downloaded() {
    let bcc = "UPDATE messages SET bcc_json = '[]' WHERE id = ?1";
    let listed = "UPDATE messages SET jmap_attachments_blob_id = jmap_blob_id WHERE id = ?1";
    let file = "INSERT INTO attachments (message_id, part_id, filename, mime_type, size)
                VALUES (?1, '2', 'plan.pdf', 'application/pdf', 9)";
    let cases: [(&[&'static str], bool, usize); 4] = [
        (&[bcc], false, 0),
        (&[listed, file], false, 0),
        (&[listed], true, 1),
        // Which files it has isn't known yet.
        (&[file], true, 1),
    ];
    for (changes, joins, downloads) in cases {
        let (_dir, ctx, config, mock, draft, copy) = with_copy(MockJmap::default()).await;
        for change in changes {
            run_sql(&ctx, change, copy).await;
        }
        let save = save(&ctx, draft).await;
        run_due(&ctx, &config, &mock).await;
        assert_eq!(action(&ctx, save).await.0, "done", "{changes:?}");
        let left: &[&str] = match joins {
            true => &["E-uploaded-1"],
            false => &["E-uploaded-1", "E1"],
        };
        assert_eq!(here(&ctx).await, emails(left), "{changes:?}");
        assert_eq!(
            mock.downloads.lock().unwrap().len(),
            downloads,
            "{changes:?}"
        );
        mock.task.abort();
    }
}

/// A star or a move that was queued before the draft's save finds the version
/// it was meant for gone from the server. The text here stays, while its save
/// waits and after that failed (#1639). A draft that is as the server had it
/// goes, and so does one that is to be deleted for good.
#[tokio::test]
async fn a_change_whose_email_is_gone_leaves_the_text_that_is_only_here() {
    for kind in ["star", "move", "delete_permanently"] {
        for saved in ["done", "pending", "failed"] {
            let case = format!("{kind}, save {saved}");
            let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
                places: draft_e1(),
                ..MockJmap::default()
            })
            .await;
            let changed = ctx.db.write(move |conn| {
                repo::messages::store_body(conn, draft, Some("Lunch?"), None, None, false, None)?;
                conn.execute("UPDATE messages SET internal_date = date", [])?;
                if saved != "done" {
                    conn.execute("UPDATE messages SET subject = 'Newer plans', date = 2", [])?;
                }
                let inbox = repo::folders::by_role(conn, 1, roles::INBOX)?.unwrap().id;
                let payload = json!({ "targetFolderId": inbox });
                repo::actions::enqueue(conn, 1, kind, Some(draft), None, &payload, None)
            });
            let change = changed.await.unwrap();
            let save = save(&ctx, draft).await;
            let stands = ctx
                .db
                .write(move |conn| repo::actions::set_state(conn, save, saved, None));
            stands.await.unwrap();
            put(&mock, "E1", Value::Null);
            run_due(&ctx, &config, &mock).await;
            assert_eq!(action(&ctx, change).await.0, "done", "{case}");
            let left = match (kind, saved) {
                ("delete_permanently", _) | (_, "done") => vec![],
                // Uploaded once more, with a Message-ID of its own.
                (_, "pending") => vec![Some("E-uploaded-2".to_owned())],
                _ => vec![None],
            };
            assert_eq!(here(&ctx).await, left, "{case}");
            mock.task.abort();
        }
    }
}

/// A draft goes out while its move to Drafts waits for another try: the move
/// then leaves the sent message where it is.
#[tokio::test]
async fn a_move_that_waited_leaves_the_sent_draft_in_sent() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        imported: Some(Arc::default()),
        ..MockJmap::default()
    })
    .await;
    put(&mock, "E1", draft_in("inbox-remote"));
    let moved = ctx.db.write(move |conn| {
        let folder = |role| repo::folders::by_jmap_role(conn, 1, role);
        let payload = json!({
            "srcFolderId": folder(roles::INBOX)?.unwrap().id,
            "targetFolderId": folder(roles::DRAFTS)?.unwrap().id,
        });
        let later = Some(now_ms() + 3_600_000);
        repo::actions::enqueue(conn, 1, "move", Some(draft), Some(40), &payload, later)
    });
    moved.await.unwrap();
    let send = send_of(&ctx, draft, json!({})).await;
    run_due(&ctx, &config, &mock).await;
    assert_eq!(action(&ctx, send).await.0, "done");
    try_all_again(&ctx, &config, &mock).await;
    assert_eq!(there(&mock), ["E-uploaded-1"]);
    let place = mock.places.lock().unwrap()["E-uploaded-1"].clone();
    assert_eq!(place["mailboxIds"], json!({"sent-remote": true}));
    let folder = folder_role_of(&ctx, draft).await;
    assert_eq!(folder.as_deref(), Some(roles::SENT));
    mock.task.abort();
}
