//! Send later on one device: a scheduled draft waits in the Scheduled view,
//! scheduling it again moves it instead of sending it twice, cancelling
//! leaves it a draft, and Send now tries one that failed again. A reply
//! reminder goes with a send, and brings the conversation back to the inbox.
//! The account's servers are unreachable, so nothing is ever sent.
#[path = "support/closed_port.rs"]
mod closed_port;
#[path = "support/core.rs"]
mod test_core;

use closed_port::closed_loopback_port;
use flectar_mail_core::Core;
use flectar_mail_core::config::Paths;
use flectar_mail_core::db::{Db, repo};
use flectar_mail_core::models::*;

async fn seed(db: &Db, port: u16) -> i64 {
    db.write(move |conn| {
        let account_id = repo::accounts::insert(
            conn,
            &repo::accounts::NewAccount {
                email: "later@example.com",
                display_name: Some("Later User"),
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Imap,
                username: "later",
                jmap_url: "",
                jmap_account_id: None,
                ews_url: "",
                incoming_host: "127.0.0.1",
                incoming_port: port,
                smtp_host: "127.0.0.1",
                smtp_port: port,
            },
            &AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            )),
        )?;
        for (path, role) in [
            ("INBOX", roles::INBOX),
            ("Sent", roles::SENT),
            ("Drafts", roles::DRAFTS),
            ("Archive", roles::ARCHIVE),
            ("Trash", roles::TRASH),
        ] {
            repo::folders::upsert(conn, account_id, path, None, Some(role))?;
        }
        Ok(account_id)
    })
    .await
    .expect("seed")
}

async fn draft(core: &Core, account_id: i64) -> i64 {
    core.save_draft(SaveDraftArgs {
        draft_id: None,
        account_id,
        from: None,
        to: vec![Address {
            name: Some("Alice Chen".into()),
            email: "alice@example.com".into(),
        }],
        cc: vec![],
        bcc: vec![],
        subject: "Monday plans".into(),
        body_text: "See you on Monday.".into(),
        body_html: None,
        mode: "new".into(),
        in_reply_to_message_id: None,
        in_reply_to_header: None,
        attachments: vec![],
        request_read_receipt: false,
        importance: Default::default(),
    })
    .await
    .expect("save draft")
}

async fn drafts(core: &Core) -> usize {
    core.list_threads(View::Drafts, None, None, None, None, (None, 10))
        .await
        .unwrap()
        .threads
        .len()
}

async fn scheduled_threads(core: &Core) -> usize {
    core.list_threads(View::Scheduled, None, None, None, None, (None, 10))
        .await
        .unwrap()
        .threads
        .len()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scheduled_draft_waits_moves_and_cancels() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    let draft_id = draft(&core, account_id).await;
    let in_an_hour = now_ms() + 3_600_000;
    let first = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(in_an_hour),
            remind_at: None,
        })
        .await
        .expect("schedule");
    assert_eq!(scheduled_threads(&core).await, 1);
    assert_eq!(
        drafts(&core).await,
        0,
        "a scheduled draft waits in Scheduled, not Drafts"
    );

    // Scheduling it again moves the one send.
    let tomorrow = now_ms() + 86_400_000;
    let second = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(tomorrow),
            remind_at: None,
        })
        .await
        .expect("reschedule");
    assert_eq!(second.action_id, first.action_id);
    let scheduled = core.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].draft_id, draft_id);
    assert_eq!(scheduled[0].send_at, tomorrow);

    // Cancelling leaves it a draft.
    assert_eq!(
        core.cancel_scheduled_send(draft_id).await.unwrap(),
        CancelledSend::Cancelled
    );
    assert!(core.scheduled_sends().await.unwrap().is_empty());
    assert_eq!(scheduled_threads(&core).await, 0);
    assert_eq!(drafts(&core).await, 1);
}

/// Mail that waits to be sent stays where it is as the rest of its
/// conversation moves, and its send files it. A move of nothing else is
/// refused, with what to do, until the send is cancelled. A send on its way
/// out can't be cancelled, and a send its mail server took went out.
#[tokio::test(flavor = "multi_thread")]
async fn a_scheduled_draft_stays_out_of_moves_until_its_send_is_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    let draft_id = draft(&core, account_id).await;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(now_ms() + 3_600_000),
        remind_at: None,
    })
    .await
    .expect("schedule");
    let thread_id = core.scheduled_sends().await.unwrap()[0].thread_id.unwrap();
    let (received, trash) = db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, subject, from_addr, date)
                 SELECT ?1, ?2, id, 1, 'Monday plans', 'alice@example.com', 1000
                 FROM folders WHERE account_id = ?2 AND role = 'inbox'",
                [thread_id, account_id],
            )?;
            let received = conn.last_insert_rowid();
            let trash = repo::folders::by_role(conn, account_id, roles::TRASH)?.unwrap().id;
            Ok((received, trash))
        })
        .await
        .unwrap();
    let file = async |kind, target, folder: Option<i64>| {
        core.perform_action(PerformActionArgs {
            kind,
            target,
            params: folder.map(|id| ActionParams {
                target_folder_id: Some(id),
                ..Default::default()
            }),
        })
        .await
        .map(|result| result.action_ids.len())
    };
    let thread = || ActionTarget::Threads(vec![thread_id]);
    let message = |id| ActionTarget::Messages(vec![id]);
    let folder_role = async |id: i64| {
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE m.id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap()
    };

    // What a move keeps back is known before anything changes.
    let kept = core
        .kept_for_sending(vec![
            (ActionKind::Trash, thread(), None),
            (ActionKind::Trash, message(draft_id), None),
            (ActionKind::Archive, message(received), None),
            (ActionKind::MarkRead, message(draft_id), None),
        ])
        .await
        .unwrap();
    let scheduled = |moves_other_mail| KeptForSending {
        scheduled: vec![draft_id],
        sending: vec![],
        moves_other_mail,
    };
    assert_eq!(
        kept,
        [Some(scheduled(true)), Some(scheduled(false)), None, None]
    );

    // A move of the draft alone is refused, with what to do.
    for (kind, folder) in [
        (ActionKind::Trash, None),
        (ActionKind::Archive, None),
        (ActionKind::Move, Some(trash)),
    ] {
        let refused = file(kind, message(draft_id), folder)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("Cancel send first"), "{kind:?}: {refused}");
    }
    // The rest of its conversation moves without it.
    assert_eq!(file(ActionKind::Trash, thread(), None).await.unwrap(), 1);
    assert_eq!(folder_role(received).await, roles::TRASH);
    assert_eq!(folder_role(draft_id).await, roles::DRAFTS);
    assert_eq!(scheduled_threads(&core).await, 1);

    // A send that failed waits for the user, in Scheduled.
    db.write(|conn| {
        conn.execute(
            "UPDATE pending_actions SET state = 'failed' WHERE kind = 'send'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(
        file(ActionKind::Archive, message(draft_id), None)
            .await
            .is_err()
    );

    // Cancelled, the draft moves like any other.
    core.cancel_scheduled_send(draft_id).await.unwrap();
    assert_eq!(
        core.kept_for_sending(vec![(ActionKind::Trash, message(draft_id), None)])
            .await
            .unwrap(),
        [None]
    );
    assert_eq!(
        file(ActionKind::Trash, message(draft_id), None)
            .await
            .unwrap(),
        1
    );
    assert_eq!(drafts(&core).await, 0);

    // On its way out, as in the undo-send window, a send can't be cancelled.
    let sending = draft(&core, account_id).await;
    let send = db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                account_id,
                "send",
                Some(sending),
                None,
                &serde_json::json!({ "draftId": sending, "scheduled": false }),
                Some(now_ms() + 3_600_000),
            )
        })
        .await
        .unwrap();
    assert_eq!(
        core.kept_for_sending(vec![(ActionKind::Trash, message(sending), None)])
            .await
            .unwrap(),
        [Some(KeptForSending {
            scheduled: vec![],
            sending: vec![sending],
            moves_other_mail: false,
        })]
    );
    let refused = file(ActionKind::Trash, message(sending), None)
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("being sent"), "{refused}");

    // Its mail server took it, so it went out, though filing it failed.
    db.write(move |conn| {
        conn.execute(
            "UPDATE pending_actions
             SET state = 'failed',
                 payload = json_set(payload, '$.scheduled', json('true'),
                                    '$.jmapSubmissionAccepted', json('true'))
             WHERE id = ?1",
            [send],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(
        file(ActionKind::Trash, message(sending), None)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_draft_is_not_deleted_until_its_send_is_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    // A scheduled draft thrown away elsewhere a year ago, in a conversation
    // thrown away since.
    let draft_id = draft(&core, account_id).await;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(now_ms() + 3_600_000),
        remind_at: None,
    })
    .await
    .expect("schedule");
    let thread_id = core.scheduled_sends().await.unwrap()[0].thread_id.unwrap();
    let to_trash = async |id: i64| {
        db.write(move |conn| {
            conn.execute(
                "UPDATE messages SET folder_id =
                   (SELECT f.id FROM folders f JOIN messages m ON m.account_id = f.account_id
                    WHERE m.id = ?1 AND f.role = 'trash')
                 WHERE id = ?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    };
    to_trash(draft_id).await;
    let received = db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET folder_since = 0 WHERE id = ?1",
                [draft_id],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, uid, subject, from_addr, date)
                 SELECT ?1, ?2, id, 1, 'Monday plans', 'alice@example.com', 1000
                 FROM folders WHERE account_id = ?2 AND role = 'trash'",
                [thread_id, account_id],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .await
        .unwrap();
    let delete = async |target| {
        core.perform_action(PerformActionArgs {
            kind: ActionKind::DeletePermanently,
            target,
            params: None,
        })
        .await
        .map(|result| result.action_ids.len())
    };
    let thread = || ActionTarget::Threads(vec![thread_id]);
    let message = |id| ActionTarget::Messages(vec![id]);
    let deletions = async |id: i64| -> i64 {
        db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM pending_actions
                 WHERE message_id = ?1 AND kind = 'delete_permanently'",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
    };

    // What a deletion keeps back is known before anything changes. Emptying
    // Trash keeps nothing back.
    let scheduled = |moves_other_mail| KeptForSending {
        scheduled: vec![draft_id],
        sending: vec![],
        moves_other_mail,
    };
    assert_eq!(
        core.kept_for_sending(vec![
            (ActionKind::DeletePermanently, thread(), None),
            (ActionKind::DeletePermanently, message(draft_id), None),
        ])
        .await
        .unwrap(),
        [Some(scheduled(true)), Some(scheduled(false))]
    );
    for account in [None, Some(account_id)] {
        assert_eq!(
            core.waiting_in_trash(account).await.unwrap(),
            Some(scheduled(false))
        );
    }
    assert_eq!(
        core.waiting_in_trash(Some(account_id + 1)).await.unwrap(),
        None
    );

    // Deleting the draft alone, or emptying Trash, is refused with what to
    // do.
    let refused = delete(message(draft_id)).await.unwrap_err().to_string();
    assert!(refused.contains("Cancel send first"), "{refused}");
    for account in [None, Some(account_id)] {
        let refused = core.empty_trash(account).await.unwrap_err().to_string();
        assert!(refused.contains("Cancel send first"), "{refused}");
    }
    // Trash empties itself of old mail without it.
    core.set_folder_cleanup(30, 0).await.unwrap();
    assert_eq!(core.empty_old_mail().await.unwrap(), 0);
    assert_eq!(deletions(draft_id).await, 0);
    // The rest of its conversation goes without it.
    assert_eq!(delete(thread()).await.unwrap(), 1);
    assert_eq!(deletions(received).await, 1);
    assert_eq!(deletions(draft_id).await, 0);
    assert_eq!(scheduled_threads(&core).await, 1);

    // Cancelled, the draft is deleted like any other.
    core.cancel_scheduled_send(draft_id).await.unwrap();
    assert_eq!(core.waiting_in_trash(None).await.unwrap(), None);
    assert_eq!(delete(message(draft_id)).await.unwrap(), 1);

    // On its way out, as in the undo-send window, a send can't be cancelled.
    let sending = draft(&core, account_id).await;
    db.write(move |conn| {
        repo::actions::enqueue(
            conn,
            account_id,
            "send",
            Some(sending),
            None,
            &serde_json::json!({ "draftId": sending, "scheduled": false }),
            Some(now_ms() + 3_600_000),
        )
    })
    .await
    .unwrap();
    to_trash(sending).await;
    let on_its_way = KeptForSending {
        scheduled: vec![],
        sending: vec![sending],
        moves_other_mail: false,
    };
    assert_eq!(
        core.kept_for_sending(vec![(
            ActionKind::DeletePermanently,
            message(sending),
            None
        )])
        .await
        .unwrap(),
        [Some(on_its_way.clone())]
    );
    assert_eq!(core.waiting_in_trash(None).await.unwrap(), Some(on_its_way));
    let refused = delete(message(sending)).await.unwrap_err().to_string();
    assert!(refused.contains("being sent"), "{refused}");
    let refused = core.empty_trash(None).await.unwrap_err().to_string();
    assert!(refused.contains("being sent"), "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_send_in_the_undo_window_is_not_scheduled() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    let draft_id = draft(&core, account_id).await;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: None,
        remind_at: None,
    })
    .await
    .expect("send");
    assert!(core.scheduled_sends().await.unwrap().is_empty());
    assert_eq!(scheduled_threads(&core).await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reminder_comes_after_the_send() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    let draft_id = draft(&core, account_id).await;
    let send_at = now_ms() + 86_400_000;
    let refused = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(send_at),
            remind_at: Some(send_at - 3_600_000),
        })
        .await;
    assert!(refused.is_err());
    assert!(core.scheduled_sends().await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn send_now_tries_a_failed_send_again() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    let draft_id = draft(&core, account_id).await;
    let action_id = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(now_ms() + 3_600_000),
            remind_at: None,
        })
        .await
        .expect("schedule")
        .action_id;
    // Every try failed, and it waits for the user.
    db.write(move |conn| {
        conn.execute(
            "UPDATE pending_actions SET state = 'failed', attempts = 5,
                    last_error = 'connection refused'
             WHERE id = ?1",
            [action_id],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(core.scheduled_sends().await.unwrap()[0].state, "failed");

    assert!(core.send_now(action_id).await.unwrap());
    let (state, attempts, error, scheduled) = db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, attempts, last_error, json_extract(payload, '$.scheduled')
                 FROM pending_actions WHERE id = ?1",
                [action_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, bool>(3)?,
                    ))
                },
            )?)
        })
        .await
        .unwrap();
    assert_eq!((state.as_str(), attempts, error), ("pending", 0, None));
    assert!(!scheduled, "sent now, it leaves Scheduled");
    assert!(core.scheduled_sends().await.unwrap().is_empty());
}

async fn inbox(core: &Core) -> Vec<ThreadSummary> {
    core.list_threads(View::Inbox, None, None, None, None, (None, 10))
        .await
        .unwrap()
        .threads
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_send_takes_its_reply_reminder() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();
    let reminders = || {
        let db = db.clone();
        async move {
            db.read(|conn| repo::reply_reminders::all(conn))
                .await
                .unwrap()
                .len()
        }
    };

    let draft_id = draft(&core, account_id).await;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(now_ms() + 3_600_000),
        remind_at: Some(now_ms() + 3 * 24 * 3_600_000),
    })
    .await
    .expect("schedule");
    assert_eq!(reminders().await, 1);
    assert_eq!(
        core.cancel_scheduled_send(draft_id).await.unwrap(),
        CancelledSend::Cancelled
    );
    assert_eq!(reminders().await, 0, "nothing waits for a reply to it");

    // Scheduled again with one, then deleted: it goes too.
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(now_ms() + 3_600_000),
        remind_at: Some(now_ms() + 3 * 24 * 3_600_000),
    })
    .await
    .expect("schedule");
    assert_eq!(reminders().await, 1);
    core.delete_draft(draft_id).await.unwrap();
    assert_eq!(reminders().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_reminder_goes_with_the_send_and_brings_the_conversation_back() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    let draft_id = draft(&core, account_id).await;
    let remind_at = now_ms() + 3 * 24 * 3_600_000;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(now_ms() + 3_600_000),
        remind_at: Some(remind_at),
    })
    .await
    .expect("schedule");
    // The draft now has the Message-ID it goes out with, and the reminder
    // names it.
    let (message_id, reminders) = db
        .read(move |conn| {
            let message_id: String = conn.query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                [draft_id],
                |row| row.get(0),
            )?;
            Ok((message_id, repo::reply_reminders::all(conn)?))
        })
        .await
        .unwrap();
    assert!(message_id.ends_with("@example.com"), "{message_id}");
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].message_id, message_id);
    assert_eq!(reminders[0].remind_at, remind_at);

    // Not sent yet when the time comes: it waits.
    let checked = db
        .write(move |conn| repo::reply_reminders::check(conn, remind_at))
        .await
        .unwrap();
    assert!(checked.due.is_empty());

    // Sent, filed in Sent, and nobody replied: back at the top of the inbox.
    db.write(move |conn| {
        conn.execute(
            "UPDATE messages SET is_draft = 0, is_outgoing = 1, date = ?2,
                    folder_id = (SELECT id FROM folders WHERE role = 'sent')
             WHERE id = ?1",
            rusqlite::params![draft_id, now_ms()],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    assert!(inbox(&core).await.is_empty());
    let checked = db
        .write(move |conn| repo::reply_reminders::check(conn, remind_at))
        .await
        .unwrap();
    assert_eq!(checked.due.len(), 1);
    let listed = inbox(&core).await;
    assert_eq!(listed.len(), 1);
    assert!(listed[0].reply_reminder_due);
    assert_eq!(listed[0].last_message_at, remind_at);

    // Dismissed: it leaves the inbox, where its mail never was.
    let thread_id = listed[0].id;
    core.dismiss_reply_reminder(thread_id).await.unwrap();
    assert!(inbox(&core).await.is_empty());
    assert!(
        db.read(|conn| repo::reply_reminders::all(conn))
            .await
            .unwrap()
            .is_empty()
    );

    // Set again from the conversation: it names the message the user sent.
    let later = remind_at + 3_600_000;
    core.set_reply_reminder(thread_id, None, later)
        .await
        .unwrap();
    let reminders = db
        .read(|conn| repo::reply_reminders::all(conn))
        .await
        .unwrap();
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].message_id, message_id);
    assert_eq!(reminders[0].remind_at, later);
    assert_eq!(reminders[0].thread_id, Some(thread_id));
    // A conversation with nothing the user sent has nothing to wait for.
    let incoming = db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET is_outgoing = 0 WHERE id = ?1",
                [draft_id],
            )?;
            Ok(())
        })
        .await;
    assert!(incoming.is_ok());
    assert!(
        core.set_reply_reminder(thread_id, None, later)
            .await
            .is_err()
    );
}

/// A JMAP account with Drafts, Sent and Scheduled, on a server that holds
/// submissions for up to 30 days.
async fn seed_jmap(db: &Db, port: u16) -> i64 {
    db.write(move |conn| {
        let account_id = repo::accounts::insert(
            conn,
            &repo::accounts::NewAccount {
                email: "later@example.com",
                display_name: Some("Later User"),
                avatar_url: None,
                provider: Provider::Generic,
                auth_kind: AuthKind::Password,
                mail_protocol: MailProtocol::Jmap,
                username: "later",
                jmap_url: &format!("http://127.0.0.1:{port}"),
                jmap_account_id: Some("u1"),
                ews_url: "",
                incoming_host: "",
                incoming_port: 0,
                smtp_host: "",
                smtp_port: 0,
            },
            &AccountSettings::new(MailConnectionSettings::new(
                ConnectionSecurity::Tls,
                ConnectionSecurity::Tls,
            )),
        )?;
        for (remote, name, role) in [
            ("m-inbox", "Inbox", roles::INBOX),
            ("m-drafts", "Drafts", roles::DRAFTS),
            ("m-sent", "Sent", roles::SENT),
            ("m-scheduled", "Scheduled", roles::SCHEDULED),
        ] {
            repo::folders::upsert_jmap(conn, account_id, remote, name, Some(role))?;
        }
        conn.execute(
            "UPDATE accounts SET jmap_max_delayed_send = ?2 WHERE id = ?1",
            rusqlite::params![account_id, 30 * 86_400],
        )?;
        Ok(account_id)
    })
    .await
    .expect("seed")
}

async fn send_row(db: &Db) -> (serde_json::Value, i64) {
    db.read(|conn| {
        Ok(conn.query_row(
            "SELECT payload, not_before FROM pending_actions
             WHERE kind = 'send' ORDER BY id DESC LIMIT 1",
            [],
            |row| {
                Ok((
                    serde_json::from_str(&row.get::<_, String>(0)?).unwrap(),
                    row.get(1)?,
                ))
            },
        )?)
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jmap_server_that_holds_mail_is_handed_what_it_can_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(tmp.path());
    paths.ensure().unwrap();
    let db = Db::open(&paths.db_file()).unwrap();
    let (port, _port_in_use) = closed_loopback_port();
    let account_id = seed_jmap(&db, port).await;
    let core = test_core::start(Paths::for_tests(tmp.path()))
        .await
        .unwrap();

    // An hour on: handed to the server at once, it waits there.
    let draft_id = draft(&core, account_id).await;
    let in_an_hour = now_ms() + 3_600_000;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(in_an_hour),
        remind_at: None,
    })
    .await
    .expect("schedule");
    let (payload, not_before) = send_row(&db).await;
    assert_eq!(payload["serverHold"], true);
    assert_eq!(payload["sendAt"], in_an_hour);
    assert!(not_before <= now_ms());
    let scheduled = core.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].send_at, in_an_hour);

    // Further off than the server holds mail: this device sends it.
    let in_two_months = now_ms() + 60 * 86_400_000;
    core.queue_send(QueueSendArgs {
        draft_id,
        send_at: Some(in_two_months),
        remind_at: None,
    })
    .await
    .expect("reschedule");
    let (payload, not_before) = send_row(&db).await;
    assert!(payload.get("serverHold").is_none());
    assert_eq!(not_before, in_two_months);
    assert_eq!(
        core.scheduled_sends().await.unwrap()[0].send_at,
        in_two_months
    );

    // Not handed over yet, so cancelling here is enough.
    assert_eq!(
        core.cancel_scheduled_send(draft_id).await.unwrap(),
        CancelledSend::Cancelled
    );
    assert!(core.scheduled_sends().await.unwrap().is_empty());
}
