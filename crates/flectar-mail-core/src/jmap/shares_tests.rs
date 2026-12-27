//! A mail account someone else shares with the user (RFC 8621 section 1.4),
//! which shows them only some mailboxes, and doesn't tell of all that
//! happens in them.

use super::filing_tests::{ARCHIVE, INBOX, PROJECT, TRASH, act, filed, here};
use super::*;

/// A mailbox its owner keeps to themselves.
const PRIVATE: &str = "private-remote";

/// The account of [`fixture`], as one that opens with the user's sign-in.
pub(super) async fn shared_fixture() -> (tempfile::TempDir, SyncCtx, AccountConfig) {
    let (dir, ctx, mut config) = fixture().await;
    config.settings.connection.oauth_login_email = Some("reader@mail.example".into());
    config.jmap_account_id = Some("mail-account".into());
    (dir, ctx, config)
}

/// Email `id`, in a conversation of its own.
fn mail(id: &str, mailboxes: &[&str]) -> Value {
    in_mailboxes(email(id, &format!("thread-{id}")), mailboxes)
}

/// What Mailbox/changes or Email/changes tells of.
fn told(created: &[&str], updated: &[&str]) -> Option<Value> {
    Some(json!({
        "created": created, "updated": updated, "destroyed": [], "hasMoreChanges": false
    }))
}

/// A server that shares `emails`, whose mailboxes are at `state`: the Inbox
/// and those of `others`.
fn sharing(state: &'static str, others: &[&str], emails: Vec<Value>) -> MockJmap {
    let mut mailboxes = vec![mailbox(INBOX, "Inbox", Some("inbox"))];
    mailboxes.extend(others.iter().map(|id| mailbox(id, id, None)));
    MockJmap {
        shared: true,
        mailbox_state: state,
        mailboxes,
        emails,
        max_objects_in_get: 500,
        ..MockJmap::default()
    }
}

/// Reads the account's mailboxes and follows their changes, as a pass of
/// its worker does around its mail.
async fn follow(ctx: &SyncCtx, config: &AccountConfig, mock: &Mock) {
    sync_mailboxes(ctx, config.id, &mock.connected)
        .await
        .unwrap();
    follow_mailbox_changes(ctx, config, &mock.connected)
        .await
        .unwrap();
}

/// A pass of the account's worker over its mail.
pub(super) async fn pass_over(ctx: &SyncCtx, config: &AccountConfig, c: &ConnectedClient) {
    sync_mailboxes(ctx, config.id, c).await.unwrap();
    run_sync(ctx, config, c).await.unwrap();
    follow_mailbox_changes(ctx, config, c).await.unwrap();
}

/// [`pass_over`] the account on `server`.
async fn pass(ctx: &SyncCtx, config: &AccountConfig, server: MockJmap) -> Mock {
    let mock = server.start().await;
    pass_over(ctx, config, &mock.connected).await;
    mock
}

/// What `mock` was asked to compare its mail by, which leaves out how much
/// of it is unread.
fn compared(mock: &Mock) -> Vec<Value> {
    let mut queries = mock.calls("Email/query");
    queries.retain(|query| !query["filter"].to_string().contains("notKeyword"));
    queries
}

/// Stalwart doesn't say when mail of a share is deleted, or goes to a
/// mailbox that isn't shared.
#[tokio::test]
async fn mail_that_leaves_a_share_without_a_word_leaves_here_too() {
    let (_dir, ctx, config) = shared_fixture().await;
    let first = vec![
        mail("deleted", &[INBOX]),
        mail("kept", &[INBOX]),
        mail("taken-back", &[INBOX, PROJECT]),
    ];
    pass(&ctx, &config, sharing("mailboxes-0", &[PROJECT], first)).await;
    assert_eq!(stored_mail(&ctx).await, ["deleted", "kept", "taken-back"]);

    // Mail in no mailbox the user sees isn't found any more.
    let mock = pass(
        &ctx,
        &config,
        MockJmap {
            changes: told(&[], &[]),
            mailbox_changes: told(&[], &[INBOX]),
            ..sharing(
                "mailboxes-1",
                &[PROJECT],
                vec![mail("kept", &[INBOX]), mail("taken-back", &[PROJECT])],
            )
        },
    )
    .await;
    assert_eq!(stored_mail(&ctx).await, ["kept", "taken-back"]);
    assert_eq!(here(&ctx, "taken-back").await, [PROJECT]);
    // Only the Inbox changed: its mail is counted, then listed.
    let queries = compared(&mock);
    assert_eq!(queries.len(), 2);
    assert_eq!(queries[0]["filter"], json!({"inMailbox": INBOX}));
    assert_eq!(queries[0]["limit"], 1);
    assert_eq!(queries[1]["filter"], json!({"inMailbox": INBOX}));

    // While they hold the same mail, nothing is listed.
    let mock = pass(
        &ctx,
        &config,
        MockJmap {
            changes: told(&[], &[]),
            mailbox_changes: told(&[], &[INBOX, PROJECT]),
            ..sharing(
                "mailboxes-2",
                &[PROJECT],
                vec![mail("kept", &[INBOX]), mail("taken-back", &[PROJECT])],
            )
        },
    )
    .await;
    assert_eq!(compared(&mock).len(), 2);
    assert!(mock.calls("Email/get").is_empty());
}

/// Everyone has a read state of their own in a share on Cyrus, whose
/// unreadEmails are the owner's.
#[tokio::test]
async fn a_share_counts_what_the_user_has_not_read() {
    let (_dir, ctx, mut config) = shared_fixture().await;
    config.settings.mail_history = MailHistory::OneMonth;
    let ago = |id: &str, days: i64, keywords: Value| {
        let at = chrono::Utc::now() - chrono::Duration::days(days);
        let mut mail = received(mail(id, &[INBOX]), at);
        mail["keywords"] = keywords;
        mail
    };
    let server = MockJmap {
        mailboxes: vec![counted(INBOX, "Inbox", Some("inbox"), 40)],
        ..sharing(
            "mailboxes-0",
            &[],
            vec![
                ago("read", 2, json!({"$seen": true})),
                ago("unread", 2, json!({})),
                // Too old to be here.
                ago("old-draft", 90, json!({"$draft": true})),
                ago("old-read", 90, json!({"$seen": true})),
                ago("old-unread", 90, json!({})),
            ],
        )
    };
    pass(&ctx, &config, server).await;
    assert_eq!(stored_mail(&ctx).await, ["read", "unread"]);
    assert_eq!(only_on_server(&ctx).await.0, Some(1));
}

/// A draft discarded here is still in its mailbox until the server is told,
/// which doesn't bring it back.
#[tokio::test]
async fn a_draft_discarded_in_a_share_stays_away() {
    let (_dir, ctx, config) = shared_fixture().await;
    let drafts = || vec![mail("discarded", &[PROJECT]), mail("kept", &[PROJECT])];
    pass(&ctx, &config, sharing("mailboxes-0", &[PROJECT], drafts())).await;
    ctx.db
        .write(|conn| {
            conn.execute_batch(
                "DELETE FROM messages WHERE jmap_id = 'discarded';
                 INSERT INTO pending_actions (account_id, kind, payload, created_at)
                 VALUES (1, 'delete_draft', '{\"jmapEmailId\": \"discarded\"}', 0);",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let server = |state| MockJmap {
        changes: told(&[], &[]),
        mailbox_changes: told(&[], &[PROJECT]),
        ..sharing(state, &[PROJECT], drafts())
    };
    let mock = pass(&ctx, &config, server("mailboxes-1")).await;
    assert_eq!(stored_mail(&ctx).await, ["kept"]);
    assert!(mock.calls("Email/query").is_empty());

    // Should the server have kept it after all, it's back.
    ctx.db
        .write(|conn| {
            conn.execute("DELETE FROM pending_actions", [])?;
            Ok(())
        })
        .await
        .unwrap();
    pass(&ctx, &config, server("mailboxes-1")).await;
    assert_eq!(stored_mail(&ctx).await, ["discarded", "kept"]);
}

/// Mail goes on leaving with its owner's once it is older than the mail
/// history, and so does what came here from before that, such as by a search.
#[tokio::test]
async fn mail_from_before_the_history_leaves_a_share_too() {
    let (_dir, ctx, mut config) = shared_fixture().await;
    let ago = |id: &str, days: i64, mailbox: &str| {
        let at = chrono::Utc::now() - chrono::Duration::days(days);
        received(mail(id, &[mailbox]), at)
    };
    // The account was read in full 100 days ago, with six months of mail.
    let first = vec![
        ago("aged", 200, INBOX),
        ago("aged-deleted", 200, INBOX),
        ago("found", 400, INBOX),
        ago("found-deleted", 400, INBOX),
        ago("found-moved", 400, INBOX),
        ago("recent", 2, INBOX),
    ];
    pass(&ctx, &config, sharing("mailboxes-0", &[PROJECT], first)).await;
    config.settings.mail_history = MailHistory::SixMonths;
    let read_at = now_ms() - 100 * 24 * 60 * 60 * 1000;
    ctx.db
        .write(move |conn| {
            conn.execute("UPDATE jmap_sync_state SET last_full_sync = ?1", [read_at])?;
            Ok(())
        })
        .await
        .unwrap();

    let mock = pass(
        &ctx,
        &config,
        MockJmap {
            changes: told(&[], &[]),
            mailbox_changes: told(&[], &[INBOX]),
            ..sharing(
                "mailboxes-1",
                &[PROJECT],
                vec![
                    ago("aged", 200, INBOX),
                    ago("found", 400, INBOX),
                    ago("found-moved", 400, PROJECT),
                    // Another from then, which was never here.
                    ago("not-here", 400, INBOX),
                    ago("recent", 2, INBOX),
                ],
            )
        },
    )
    .await;
    assert_eq!(
        stored_mail(&ctx).await,
        ["aged", "found", "found-moved", "recent"]
    );
    assert_eq!(here(&ctx, "found-moved").await, [PROJECT]);

    // The next time the Inbox changes, its older mail is only counted.
    let read = mock.calls("Email/get").len();
    ctx.db
        .write(|conn| {
            conn.execute("UPDATE jmap_sync_state SET count_state = 'mailboxes-0'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let queried = compared(&mock).len();
    follow(&ctx, &config, &mock).await;
    let queries = compared(&mock).split_off(queried);
    assert_eq!(queries.len(), 2);
    assert!(queries.iter().all(|query| query["limit"] == 1));
    assert_eq!(mock.calls("Email/get").len(), read);
    assert_eq!(stored_mail(&ctx).await.len(), 4);
}

/// Nor does any server name the mail of a mailbox that is shared later, or
/// no longer.
#[tokio::test]
async fn the_mail_of_a_mailbox_shared_later_comes_and_goes_with_it() {
    let (_dir, ctx, config) = shared_fixture().await;
    let kept = || mail("kept", &[INBOX]);
    pass(&ctx, &config, sharing("mailboxes-0", &[], vec![kept()])).await;
    let mut events = ctx.bus.subscribe();
    let mut announced = async |remote_id: &str| {
        let thread = thread_of(&ctx, remote_id).await;
        std::iter::from_fn(|| events.try_recv().ok()).any(|event| {
            matches!(event, CoreEvent::MailNew { thread_ids, .. } if thread_ids.contains(&thread))
        })
    };

    // Project is shared now, with the mail it had. Mail comes into the
    // Inbox meanwhile, which is left for the next pass to announce.
    let project = || [mail("both", &[INBOX, PROJECT]), mail("old", &[PROJECT])];
    let [both, old] = project();
    let mock = MockJmap {
        changes: told(&["new"], &[]),
        mailbox_changes: told(&[PROJECT], &[INBOX]),
        ..sharing(
            "mailboxes-1",
            &[PROJECT],
            vec![
                kept(),
                both,
                old,
                // Only mail that just came in is announced.
                received(mail("new", &[INBOX]), chrono::Utc::now()),
            ],
        )
    }
    .start()
    .await;
    follow(&ctx, &config, &mock).await;
    assert_eq!(stored_mail(&ctx).await, ["both", "kept", "old"]);
    assert_eq!(here(&ctx, "both").await, [INBOX, PROJECT]);
    assert!(!announced("old").await);
    run_live_sync(&ctx, &config, &mock.connected, 0)
        .await
        .unwrap();
    assert_eq!(stored_mail(&ctx).await, ["both", "kept", "new", "old"]);
    assert!(announced("new").await);

    // Shared no longer, it takes its mail along, but for what is elsewhere
    // too.
    pass(
        &ctx,
        &config,
        MockJmap {
            changes: told(&[], &[]),
            mailbox_changes: told(&[], &[]),
            ..sharing(
                "mailboxes-2",
                &[],
                vec![kept(), mail("both", &[INBOX]), mail("new", &[INBOX])],
            )
        },
    )
    .await;
    assert_eq!(stored_mail(&ctx).await, ["both", "kept", "new"]);
    assert_eq!(here(&ctx, "both").await, [INBOX]);

    // A mailbox that is still listed, but not to be read, goes the same way.
    let unreadable = |id: &str| {
        let mut mailbox = mailbox(id, id, None);
        mailbox["myRights"]["mayReadItems"] = json!(false);
        mailbox
    };
    let [both, old] = project();
    let mut server = MockJmap {
        changes: told(&[], &[]),
        mailbox_changes: told(&[PROJECT], &[]),
        ..sharing(
            "mailboxes-3",
            &[PROJECT],
            vec![kept(), both, old, mail("new", &[INBOX])],
        )
    };
    pass(&ctx, &config, server).await;
    assert_eq!(here(&ctx, "old").await, [PROJECT]);
    server = MockJmap {
        changes: told(&[], &[]),
        mailbox_changes: told(&[], &[PROJECT]),
        ..sharing(
            "mailboxes-4",
            &[],
            vec![kept(), mail("both", &[INBOX]), mail("new", &[INBOX])],
        )
    };
    server.mailboxes.push(unreadable(PROJECT));
    let mock = pass(&ctx, &config, server).await;
    assert_eq!(stored_mail(&ctx).await, ["both", "kept", "new"]);
    // Nor is it asked for its mail.
    assert!(
        mock.calls("Email/query")
            .iter()
            .all(|query| !query["filter"].to_string().contains(PROJECT))
    );
}

async fn thread_of(ctx: &SyncCtx, remote_id: &str) -> i64 {
    let remote_id = remote_id.to_owned();
    ctx.db
        .read(move |conn| Ok(repo::messages::by_jmap_id(conn, 1, &remote_id)?.unwrap()))
        .await
        .unwrap()
        .thread_id
        .unwrap()
}

/// One Email that leaves a large mailbox is found by counting, a part of the
/// mailbox at a time, rather than by listing all of it.
#[tokio::test]
async fn a_large_mailbox_is_listed_only_where_it_differs() {
    let (_dir, ctx, mut config) = shared_fixture().await;
    config.settings.mail_history = MailHistory::OneMonth;
    let minute = 60 * 1000;
    let newest = now_ms() / 1000 * 1000 - minute;
    let received = move |minutes: i64| newest - minutes * minute;
    const MAIL: i64 = 1_600;
    // What the user opened from before their mail history is looked up
    // instead.
    let older = 60 * 24 * 90;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            for minutes in (0..MAIL).chain([older]) {
                tx.execute(
                    "INSERT INTO messages (account_id, folder_id, subject, from_addr, date,
                                           jmap_id, jmap_blob_id)
                     VALUES (1, 1, 'Mail', 'sender@mail.example', ?2, ?1, 'blob-' || ?1)",
                    params![format!("E{minutes}"), received(minutes)],
                )?;
                tx.execute(
                    "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, 1)",
                    [tx.last_insert_rowid()],
                )?;
            }
            tx.execute(
                "INSERT INTO jmap_sync_state (account_id, email_state, count_state)
                 VALUES (1, 'state-0', 'mailboxes-0')",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    let emails = (0..MAIL)
        .chain([older])
        .filter(|minutes| *minutes != 700)
        .map(|minutes| {
            let mut mail = mail(&format!("E{minutes}"), &[INBOX]);
            let at = chrono::DateTime::from_timestamp_millis(received(minutes)).unwrap();
            mail["receivedAt"] = json!(at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            mail
        })
        .collect();
    let mock = MockJmap {
        mailbox_changes: told(&[], &[INBOX]),
        ..sharing("mailboxes-1", &[], emails)
    }
    .start()
    .await;
    follow(&ctx, &config, &mock).await;

    let left = stored_mail(&ctx).await;
    assert_eq!(left.len() as i64, MAIL);
    assert!(!left.contains(&"E700".to_owned()));
    assert!(left.contains(&format!("E{older}")));
    let queries = compared(&mock);
    let (counted, listed): (Vec<_>, Vec<_>) = queries.iter().partition(|query| query["limit"] == 1);
    // The whole history, then its parts, and what came before.
    assert_eq!(counted.len(), 1 + 16 + 1);
    assert_eq!(listed.len(), 1);
    let read = mock.calls("Email/get");
    assert_eq!(read.len(), 2);
    assert_eq!(read[0]["ids"], json!([format!("E{older}")]));
    assert_eq!(read[1]["ids"], json!(["E700"]));
}

/// Mail may be in a mailbox its owner doesn't share too. It stays there when
/// it is moved or thrown away: a server like Stalwart refuses to take it out.
#[tokio::test]
async fn moves_in_a_share_leave_mailboxes_the_user_does_not_see_alone() {
    let mut private = mailbox(PRIVATE, "Private", None);
    private["myRights"]["mayRemoveItems"] = json!(false);
    let server = MockJmap {
        shared: true,
        mailboxes: vec![private],
        hidden: vec![PRIVATE],
        ..MockJmap::default()
    };
    let mail: [(&str, &[&str]); 2] = [
        ("archived", &[INBOX, PRIVATE]),
        ("trashed", &[INBOX, PROJECT, PRIVATE]),
    ];
    let (_dir, ctx, config, mock) = filed(server, &mail).await;
    assert_eq!(here(&ctx, "archived").await, [INBOX]);
    assert_eq!(here(&ctx, "trashed").await, [INBOX, PROJECT]);

    act(&ctx, "archived", ActionKind::Archive, (None, None)).await;
    act(&ctx, "trashed", ActionKind::Trash, (None, None)).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    for (id, mailbox) in [("archived", ARCHIVE), ("trashed", TRASH)] {
        assert_eq!(
            mock.places.lock().unwrap()[id]["mailboxIds"],
            json!({mailbox: true, PRIVATE: true}),
            "{id}"
        );
        assert_eq!(here(&ctx, id).await, [mailbox]);
    }
    mock.task.abort();
}

/// A mailbox can be shared without the one it is in, and mail can be in one
/// that isn't (RFC 8621 section 2). In the user's own account either means
/// that the server's list is incomplete.
#[tokio::test]
async fn a_share_may_name_mailboxes_it_does_not_list() {
    for shared in [true, false] {
        let (_dir, ctx, mut config) = shared_fixture().await;
        if !shared {
            config.settings.connection.oauth_login_email = None;
        }
        let mut reports = mailbox("reports-remote", "Reports", None);
        reports["parentId"] = json!(PRIVATE);
        let mut server = sharing("mailboxes-0", &[], vec![mail("E1", &[INBOX, PRIVATE])]);
        server.shared = shared;
        let mock = server.start().await;
        sync_mailboxes(&ctx, 1, &mock.connected).await.unwrap();
        let synced = run_sync(&ctx, &config, &mock.connected).await;
        assert_eq!(synced.is_ok(), shared, "{synced:?}");
        if shared {
            assert_eq!(here(&ctx, "E1").await, [INBOX]);
            // Nor does mail in none that is listed hold the rest up. What
            // was here of it goes.
            pass(
                &ctx,
                &config,
                MockJmap {
                    changes: told(&["E2", "E3"], &["E1"]),
                    ..sharing(
                        "mailboxes-0",
                        &[],
                        vec![
                            mail("E1", &[PRIVATE]),
                            mail("E2", &[PRIVATE]),
                            mail("E3", &[INBOX]),
                        ],
                    )
                },
            )
            .await;
            assert_eq!(stored_mail(&ctx).await, ["E3"]);
        }

        let mut server = sharing("mailboxes-0", &[], Vec::new());
        server.shared = shared;
        server.mailboxes.push(reports);
        let mock = server.start().await;
        let synced = sync_mailboxes(&ctx, 1, &mock.connected).await;
        assert_eq!(synced.is_ok(), shared, "{synced:?}");
        let path = ctx
            .db
            .read(|conn| repo::folders::by_jmap_id(conn, 1, "reports-remote"))
            .await
            .unwrap()
            .map(|folder| folder.path);
        assert_eq!(path.as_deref(), shared.then_some("Reports"));
    }
}

/// Stalwart takes what goes into a share as an upload to the user's own
/// account, and other servers as one to the share.
#[tokio::test]
async fn what_goes_into_a_share_is_uploaded_where_the_server_takes_it() {
    for (own_uploads_only, account) in [(false, "mail-account"), (true, "own-account")] {
        let mock = MockJmap {
            own_uploads_only,
            ..sharing("mailboxes-0", &[], Vec::new())
        }
        .start()
        .await;
        for _ in 0..2 {
            let uploaded = mock
                .connected
                .upload(b"mail".to_vec(), "message/rfc822")
                .await
                .unwrap();
            assert_eq!(uploaded.account_id(), account);
        }
        // Once refused, the share isn't tried again.
        let tried = mock.calls("refused upload").len();
        assert_eq!(tried, usize::from(own_uploads_only));
    }
}

/// The worker of a share the user can't send from doesn't ask who they send
/// as, or for mail waiting to go out, which its server would refuse.
#[tokio::test]
async fn the_worker_of_a_share_that_does_not_send_only_reads() {
    let (_dir, ctx, mut config) = shared_fixture().await;
    let mut server = MockJmap {
        read_only: true,
        max_delayed_send: 3_600,
        ..sharing("mailboxes-0", &[], vec![mail("E1", &[INBOX])])
    };
    for right in [
        "mayAddItems",
        "mayRemoveItems",
        "maySetSeen",
        "maySetKeywords",
    ] {
        server.mailboxes[0]["myRights"][right] = json!(false);
    }
    let mock = server.start().await;
    assert!(!mock.connected.supports_submission);
    // It opens with the sign-in of the user's own account.
    config.settings.receives_only = true;
    config.settings.push = false;
    let settings = config.settings.clone();
    let server = mock.connected.base_url.clone();
    ctx.db
        .write(move |conn| {
            repo::accounts::set_settings(conn, 1, &settings)?;
            conn.execute(
                "INSERT INTO accounts (id, email, username, jmap_url, provider, auth_kind,
                                       mail_protocol, incoming_host, incoming_port, smtp_host,
                                       smtp_port, created_at, settings_json)
                 SELECT 2, 'reader@mail.example', 'reader@mail.example', ?1, provider, auth_kind,
                        mail_protocol, '', 0, '', 0, 0,
                        json_remove(settings_json, '$.connection.oauthLoginEmail')
                 FROM accounts WHERE id = 1",
                [server],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    crate::accounts::credentials::store_async(
        ctx.credentials.clone(),
        2,
        Slot::Password,
        "example-password".into(),
    )
    .await
    .unwrap();

    let (commands, rx) = mpsc::channel(4);
    let (_bodies, body_rx) = mpsc::channel(4);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let (_contacts, contacts_rx) = mpsc::channel(4);
    let tasks = spawn(
        ctx.clone(),
        config,
        rx,
        body_rx,
        settings_rx,
        FolderChecks::default(),
        (contacts_rx, mpsc::channel::<()>(1).1),
    );
    let (complete, done) = oneshot::channel();
    commands
        .send(SyncCmd::SyncNow {
            complete: Some(complete),
        })
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), done)
        .await
        .expect("the worker synced")
        .unwrap()
        .unwrap();
    assert_eq!(stored_mail(&ctx).await, ["E1"]);
    for method in [
        "Identity/get",
        "EmailSubmission/query",
        "EmailSubmission/get",
    ] {
        assert!(mock.calls(method).is_empty(), "{method}");
    }
    let (inbox, longest_hold) = ctx
        .db
        .read(|conn| {
            Ok((
                repo::folders::by_jmap_id(conn, 1, INBOX)?.unwrap(),
                conn.query_row(
                    "SELECT jmap_max_delayed_send FROM accounts WHERE id = 1",
                    [],
                    |row| row.get::<_, i64>(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert!(inbox.selectable);
    assert_eq!(
        inbox.mail_rights,
        MailRights {
            add: false,
            remove: false,
            mark_read: false,
            set_keywords: false,
        }
    );
    assert_eq!(longest_hold, 0);
    for task in tasks {
        task.abort();
    }
}

/// A message that waits to go out when its share stops sending ends at once,
/// and says why.
#[tokio::test]
async fn a_send_from_a_share_that_stopped_sending_ends_at_once() {
    let (_dir, ctx, mut config, mock, draft) = with_draft(MockJmap {
        shared: true,
        read_only: true,
        ..MockJmap::default()
    })
    .await;
    config.settings.connection.oauth_login_email = Some("reader@mail.example".into());
    let send = send_of(&ctx, draft, json!({"jmapPreparedEmailId": "E1"})).await;
    execute_actions(&ctx, &config, &mock.connected)
        .await
        .unwrap();
    assert!(mock.calls("EmailSubmission/set").is_empty());
    assert_eq!(action(&ctx, send).await.0, "failed");
    let error = ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT last_error FROM pending_actions WHERE id = ?1",
                [send],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(
        error.starts_with("The server doesn't let you send from"),
        "{error}"
    );
}
