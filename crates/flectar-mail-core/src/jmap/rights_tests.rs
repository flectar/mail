//! What mailboxes let the user do with their mail, as those of someone else's
//! account may not allow everything (RFC 8621 section 2, `myRights`): here,
//! and on a server that holds the user to it.

use super::filing_tests::{ARCHIVE, INBOX, PROJECT, TRASH, filed, here};
use super::*;

const NO_SEEN: &str = "no-seen-remote";
const NO_KEYWORDS: &str = "no-keywords-remote";
const NO_ADD: &str = "no-add-remote";
const NO_REMOVE: &str = "no-remove-remote";

/// The account's label, whose keyword is `work`.
const WORK: i64 = 9;

/// A mailbox that doesn't give the user `rights`.
fn without(id: &str, rights: &[&str]) -> Value {
    let mut mailbox = mailbox(id, id, None);
    for right in rights {
        mailbox["myRights"][*right] = json!(false);
    }
    mailbox
}

/// A server with a mailbox for each right over mail, which doesn't give it.
fn guarding() -> MockJmap {
    MockJmap {
        mailboxes: vec![
            without(NO_SEEN, &["maySetSeen"]),
            without(NO_KEYWORDS, &["maySetKeywords"]),
            without(NO_ADD, &["mayAddItems"]),
            without(NO_REMOVE, &["mayRemoveItems"]),
        ],
        ..MockJmap::default()
    }
}

/// [`filed`], with the label [`WORK`].
async fn labeled(
    server: MockJmap,
    mail: &[(&str, &[&str])],
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Mock) {
    let (dir, ctx, config, mock) = filed(server, mail).await;
    ctx.db
        .write(|conn| {
            conn.execute(
                "INSERT INTO labels (id, name, keyword, scope, owner_account_id)
                 VALUES (?1, 'Work', 'work', 'account', 1)",
                [WORK],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (dir, ctx, config, mock)
}

/// Do `kind` to Email `id` alone, into `target` when it moves or copies it.
async fn act(
    ctx: &SyncCtx,
    id: &str,
    kind: ActionKind,
    target: Option<&'static str>,
) -> crate::Applied {
    let id = id.to_owned();
    ctx.db
        .write(move |conn| {
            let message = repo::messages::by_jmap_id(conn, 1, &id)?.unwrap();
            let params = ActionParams {
                target_folder_id: target
                    .map(|id| repo::folders::by_jmap_id(conn, 1, id).unwrap().unwrap().id),
                label_id: Some(WORK),
                ..Default::default()
            };
            let thread = message.thread_id.unwrap();
            crate::apply_thread_action(conn, thread, Some(&[message.id]), kind, Some(&params))
        })
        .await
        .unwrap()
}

/// Every folder allows everything here, as before its server took a right
/// away that this device hasn't read yet.
async fn allow_everything(ctx: &SyncCtx) {
    ctx.db
        .write(|conn| {
            conn.execute(
                "UPDATE folders SET can_add_mail = 1, can_remove_mail = 1, can_mark_read = 1,
                                    can_set_keywords = 1",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Email `id` as it shows here, the way [`MockJmap::places`] keeps it.
async fn shown(ctx: &SyncCtx, id: &str) -> Value {
    let mailboxes = here(ctx, id).await;
    let id = id.to_owned();
    let keywords = ctx
        .db
        .read(move |conn| {
            let row = repo::messages::by_jmap_id(conn, 1, &id)?.unwrap();
            let mut keywords = conn
                .prepare(
                    "SELECT l.keyword FROM message_labels ml JOIN labels l ON l.id = ml.label_id
                     WHERE ml.message_id = ?1",
                )?
                .query_map([row.id], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?;
            keywords.extend(row.is_read.then(|| "$seen".to_owned()));
            keywords.extend(row.is_starred.then(|| "$flagged".to_owned()));
            Ok(keywords)
        })
        .await
        .unwrap();
    let set = |names: Vec<String>| {
        let names = names.into_iter().map(|name| (name, json!(true)));
        Value::Object(names.collect())
    };
    json!({"mailboxIds": set(mailboxes), "keywords": set(keywords)})
}

/// Try action `id` again now, for the `attempts`th time since the first.
async fn try_again(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock, id: i64, attempts: i64) {
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE pending_actions SET attempts = ?2, not_before = 0 WHERE id = ?1",
                params![id, attempts],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    execute_actions(ctx, config, &mock.connected).await.unwrap();
}

#[tokio::test]
async fn folders_keep_what_the_server_lets_the_user_do() {
    let (_dir, ctx, config) = fixture().await;
    let folder = |id: &'static str| {
        let db = ctx.db.clone();
        async move {
            db.read(move |conn| repo::folders::by_jmap_id(conn, 1, id))
                .await
                .unwrap()
                .unwrap()
        }
    };
    let list = async |mailboxes: Vec<Value>| {
        let mock = MockJmap {
            mailboxes,
            max_objects_in_get: 10,
            ..MockJmap::default()
        }
        .start()
        .await;
        sync_mailboxes(&ctx, config.id, &mock.connected)
            .await
            .unwrap();
        mock.task.abort();
    };
    // Whether the mail the app shows is to be read again.
    let mut events = ctx.bus.subscribe();
    let mut told = || {
        let mut told = false;
        while let Ok(event) = events.try_recv() {
            told |= matches!(event, CoreEvent::MailUpdated { thread_ids } if thread_ids.is_empty());
        }
        told
    };

    // Only the folder in it is shared, which the server lists so that it has
    // somewhere to be (RFC 8621 section 2, `mayReadItems`).
    let everything = [
        "mayReadItems",
        "mayAddItems",
        "mayRemoveItems",
        "maySetSeen",
        "maySetKeywords",
    ];
    let mut inside = without(
        "inside",
        &["mayAddItems", "mayRemoveItems", "maySetKeywords"],
    );
    inside["parentId"] = json!("hidden");
    let mut unsaid = mailbox("unsaid", "unsaid", None);
    unsaid.as_object_mut().unwrap().remove("myRights");
    list(vec![without("hidden", &everything), inside, unsaid]).await;

    let hidden = folder("hidden").await;
    assert!(!hidden.selectable);
    let inside = folder("inside").await;
    assert!(inside.selectable);
    assert_eq!(inside.parent_id, Some(hidden.id));
    assert_eq!(
        inside.mail_rights,
        MailRights {
            add: false,
            remove: false,
            mark_read: true,
            set_keywords: false,
        }
    );
    // A server that doesn't say decides on each change.
    assert_eq!(folder("unsaid").await.mail_rights, MailRights::ALL);
    assert!(told());

    // Shared in full since, both are folders like any other.
    let mut inside = mailbox("inside", "inside", None);
    inside["parentId"] = json!("hidden");
    let shared = vec![mailbox("hidden", "hidden", None), inside];
    list(shared.clone()).await;
    for id in ["hidden", "inside"] {
        let folder = folder(id).await;
        assert!(folder.selectable, "{id}");
        assert_eq!(folder.mail_rights, MailRights::ALL, "{id}");
    }
    assert!(told());
    list(shared).await;
    assert!(!told(), "nothing changed");

    // Gone from the server, one no longer says what its mail allows.
    list(vec![without("inside", &everything)]).await;
    assert!(!folder("inside").await.mail_rights.mark_read);
    list(vec![mailbox("hidden", "hidden", None)]).await;
    let folders = ctx.db.read(|conn| repo::folders::list(conn, Some(1)));
    for folder in folders.await.unwrap() {
        assert_eq!(folder.mail_rights, MailRights::ALL, "{}", folder.path);
    }
}

/// What is refused here is what the server turns down, and nothing else is.
/// A change it turns down all the same, as the right went away since this
/// device read it, ends after a few tries: the mail shows as it is there.
#[tokio::test]
async fn mail_changes_only_as_every_mailbox_it_concerns_allows() {
    // Where mail is, what is done to it, and whether that is allowed.
    let changes: [(&[&str], ActionKind, Option<&'static str>, bool); 17] = [
        // Each mailbox it is in decides on its keywords.
        (&[PROJECT, NO_SEEN], ActionKind::MarkRead, None, false),
        (&[PROJECT, NO_KEYWORDS], ActionKind::MarkRead, None, true),
        (&[PROJECT, NO_KEYWORDS], ActionKind::Star, None, false),
        (&[PROJECT, NO_SEEN], ActionKind::Star, None, true),
        (&[PROJECT, NO_KEYWORDS], ActionKind::AddLabel, None, false),
        (&[PROJECT, NO_SEEN], ActionKind::AddLabel, None, true),
        // A move takes it out of one mailbox and puts it in another.
        (&[NO_REMOVE], ActionKind::Move, Some(PROJECT), false),
        (&[PROJECT], ActionKind::Move, Some(NO_REMOVE), true),
        (&[PROJECT], ActionKind::Move, Some(NO_ADD), false),
        (&[NO_ADD], ActionKind::Move, Some(PROJECT), true),
        // Archived, it stays in the others, and thrown away, in none.
        (&[INBOX, NO_REMOVE], ActionKind::Archive, None, true),
        (&[INBOX, NO_REMOVE], ActionKind::Trash, None, false),
        (&[INBOX, NO_REMOVE], ActionKind::Spam, None, false),
        // A copy leaves it where it is.
        (&[NO_REMOVE], ActionKind::Copy, Some(PROJECT), true),
        (&[PROJECT], ActionKind::Copy, Some(NO_ADD), false),
        // Deleted for good, it only leaves Trash when it is elsewhere too.
        (
            &[TRASH, NO_REMOVE],
            ActionKind::DeletePermanently,
            None,
            true,
        ),
        (&[ARCHIVE, NO_ADD], ActionKind::Unarchive, None, true),
    ];
    let ids: Vec<_> = (0..changes.len())
        .map(|index| format!("E{index}"))
        .collect();
    let mail: Vec<_> = ids
        .iter()
        .zip(&changes)
        .map(|(id, (mailboxes, ..))| (id.as_str(), *mailboxes))
        .collect();
    let (_dir, ctx, config, mock) = labeled(guarding(), &mail).await;

    let mut queued = Vec::new();
    for (id, (mailboxes, kind, target, allowed)) in ids.iter().zip(changes) {
        let what = format!("{kind:?} to {target:?} of mail in {mailboxes:?}");
        let before = shown(&ctx, id).await;
        let mut applied = act(&ctx, id, kind, target).await;
        assert_eq!(applied.refused.is_empty(), allowed, "{what}");
        if !allowed {
            assert!(applied.actions.is_empty(), "{what}");
            assert_eq!(shown(&ctx, id).await, before, "{what}, refused");
            allow_everything(&ctx).await;
            applied = act(&ctx, id, kind, target).await;
            sync_mailboxes(&ctx, config.id, &mock.connected)
                .await
                .unwrap();
        }
        assert_eq!(applied.actions.len(), 1, "{what}");
        // What is deleted for good shows until it is.
        let waits = kind == ActionKind::DeletePermanently;
        assert_eq!(shown(&ctx, id).await == before, waits, "{what}");
        queued.push((id, what, applied.actions[0].0, allowed));
    }
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    for (id, what, action_id, allowed) in queued {
        if !allowed {
            assert_eq!(action(&ctx, action_id).await.0, "pending", "{what}, once");
            try_again(&ctx, &config, &mock, action_id, MAX_REFUSALS - 1).await;
        }
        let state = if allowed { "done" } else { "failed" };
        assert_eq!(action(&ctx, action_id).await.0, state, "{what}");
        assert_eq!(
            shown(&ctx, id).await,
            mock.places.lock().unwrap()[id],
            "{what}, here and on the server"
        );
    }
    mock.task.abort();
}

#[tokio::test]
async fn a_change_turned_down_ends_once_the_server_says_how_the_mail_is() {
    let unreadable = Arc::new(AtomicBool::new(false));
    let server = MockJmap {
        fail_on: Some(("E1", unreadable.clone())),
        ..guarding()
    };
    let (_dir, ctx, config, mock) = labeled(server, &[("E1", &[NO_KEYWORDS])]).await;
    allow_everything(&ctx).await;
    let starred = act(&ctx, "E1", ActionKind::Star, None).await.actions[0].0;
    unreadable.store(true, Ordering::SeqCst);
    try_again(&ctx, &config, &mock, starred, MAX_REFUSALS - 1).await;
    // Ended now, the star would stay here alone.
    assert_eq!(action(&ctx, starred).await.0, "pending");
    assert_eq!(
        shown(&ctx, "E1").await["keywords"],
        json!({"$flagged": true})
    );

    unreadable.store(false, Ordering::SeqCst);
    try_again(&ctx, &config, &mock, starred, MAX_REFUSALS).await;
    assert_eq!(action(&ctx, starred).await.0, "failed");
    assert_eq!(shown(&ctx, "E1").await["keywords"], json!({}));
    mock.task.abort();
}

/// A change that is turned down, as in an account that is read-only as a
/// whole, is tried less often than one that fails for another reason.
#[tokio::test]
async fn a_change_that_does_not_go_through_is_taken_back() {
    for (server, tries) in [
        (
            MockJmap {
                read_only: true,
                ..MockJmap::default()
            },
            MAX_REFUSALS,
        ),
        (
            MockJmap {
                refuse_updates: true,
                ..MockJmap::default()
            },
            MAX_REFUSALS,
        ),
        (
            MockJmap {
                updates_too_fast: true,
                ..MockJmap::default()
            },
            crate::queue::MAX_ATTEMPTS,
        ),
    ] {
        let mail: [(&str, &[&str]); 3] = [("E1", &[INBOX]), ("E2", &[INBOX]), ("E3", &[PROJECT])];
        let (_dir, ctx, config, mock) = labeled(server, &mail).await;
        let changes = [
            ("E1", ActionKind::MarkRead, None),
            ("E2", ActionKind::Archive, None),
            ("E3", ActionKind::Copy, Some(INBOX)),
        ];
        let mut queued = Vec::new();
        for (id, kind, target) in changes {
            queued.push((id, act(&ctx, id, kind, target).await.actions[0].0));
        }
        for (id, action_id) in queued {
            let there = mock.places.lock().unwrap()[id].clone();
            for (before, state) in [(tries - 2, "pending"), (tries - 1, "failed")] {
                assert_ne!(shown(&ctx, id).await, there, "{id}, between tries");
                try_again(&ctx, &config, &mock, action_id, before).await;
                assert_eq!(action(&ctx, action_id).await.0, state, "{id}");
            }
            assert_eq!(shown(&ctx, id).await, there, "{id}");
        }
        mock.task.abort();
    }
}

#[tokio::test]
async fn a_change_that_meets_another_goes_through_the_next_time() {
    let server = MockJmap {
        conflict: AtomicBool::new(true),
        ..guarding()
    };
    let (_dir, ctx, config, mock) = labeled(server, &[("E1", &[INBOX])]).await;
    let archived = act(&ctx, "E1", ActionKind::Archive, None).await.actions[0].0;
    let here = shown(&ctx, "E1").await;
    for (before, state) in [(0, "pending"), (1, "done")] {
        try_again(&ctx, &config, &mock, archived, before).await;
        assert_eq!(action(&ctx, archived).await.0, state);
        assert_eq!(shown(&ctx, "E1").await, here);
    }
    assert_eq!(mock.places.lock().unwrap()["E1"], here);
    mock.task.abort();
}

/// Saving a draft adds its new version before the one there goes, so that one
/// stays when the server doesn't take the new one (#1493).
#[tokio::test]
async fn a_draft_the_server_does_not_take_stays_as_it_was() {
    let (_dir, ctx, config, mock, draft) = with_draft(MockJmap {
        emails: vec![plans_draft("E1")],
        places: draft_e1(),
        changes: Some(json!({"created": [], "updated": [], "destroyed": []})),
        refuse_imports: true,
        ..MockJmap::default()
    })
    .await;
    let save = ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE jmap_sync_state SET email_state = 'state-0' WHERE account_id = 1",
                [],
            )?;
            let payload = json!({"draftId": draft});
            repo::actions::enqueue(conn, 1, "save_draft", Some(draft), Some(40), &payload, None)
        })
        .await
        .unwrap();
    for (before, state) in [(0, "pending"), (MAX_REFUSALS - 1, "failed")] {
        try_again(&ctx, &config, &mock, save, before).await;
        assert_eq!(action(&ctx, save).await.0, state);
    }
    assert!(destroyed(&mock).is_empty());
    assert_eq!(mock.places.lock().unwrap()["E1"], draft_in("drafts-remote"));

    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert!(!mock.calls("Email/changes").is_empty());
    let kept = ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, draft))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.jmap_id.as_deref(), Some("E1"));
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::DRAFTS)
    );
    mock.task.abort();
}

#[tokio::test]
async fn marking_a_mailbox_read_leaves_what_the_server_turns_down() {
    let server = MockJmap {
        max_objects_in_set: Some(2),
        ..guarding()
    };
    let mail: [(&str, &[&str]); 5] = [
        ("E0", &[INBOX, NO_SEEN]),
        ("E1", &[INBOX]),
        ("E2", &[INBOX, NO_SEEN]),
        ("E3", &[INBOX]),
        ("E4", &[INBOX]),
    ];
    let (_dir, ctx, config, mock) = labeled(server, &mail).await;
    // As marked before this device read that a mailbox doesn't allow it.
    let marked = ctx
        .db
        .write(|conn| {
            conn.execute("UPDATE messages SET is_read = 1", [])?;
            let inbox = json!({"folderId": 1, "before": now_ms()});
            repo::actions::enqueue(conn, 1, "mark_folder_read", None, None, &inbox, None)
        })
        .await
        .unwrap();
    for (before, state) in [(0, "pending"), (MAX_REFUSALS - 1, "done")] {
        try_again(&ctx, &config, &mock, marked, before).await;
        assert_eq!(action(&ctx, marked).await.0, state);
    }
    for (id, mailboxes) in mail {
        let shown = shown(&ctx, id).await;
        assert_eq!(shown, mock.places.lock().unwrap()[id], "{id}");
        let read = shown["keywords"]["$seen"] == true;
        assert_eq!(read, !mailboxes.contains(&NO_SEEN), "{id}");
    }
    mock.task.abort();
}
