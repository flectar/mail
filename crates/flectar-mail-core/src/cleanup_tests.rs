use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::db::testutil;
use std::sync::Arc;

const DAY: i64 = DAY_MS;

/// Folders 2 and 3 of account 1 are its Trash and Junk.
fn conn() -> Connection {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    conn.execute(
        "INSERT INTO folders (id, account_id, path, role) VALUES
           (2, 1, 'Trash', 'trash'), (3, 1, 'Junk', 'spam'), (4, 1, 'Labels', NULL)",
        [],
    )
    .unwrap();
    conn
}

fn folder_since(conn: &Connection, message_id: i64) -> Option<i64> {
    conn.query_row(
        "SELECT folder_since FROM messages WHERE id = ?1",
        [message_id],
        |row| row.get(0),
    )
    .unwrap()
}

fn age(conn: &Connection, message_id: i64, days: i64) {
    conn.execute(
        "UPDATE messages SET folder_since = ?2 WHERE id = ?1",
        params![message_id, now_ms() - days * DAY],
    )
    .unwrap();
}

#[test]
fn time_in_a_folder_counts_from_when_mail_went_there() {
    let conn = conn();
    let (_, message) = testutil::seed_message(&conn, "a@example.com", "Old", false);
    let arrived = folder_since(&conn, message).expect("set as it arrives");
    assert!((now_ms() - arrived).abs() < 60_000);
    // Long in the Inbox, then thrown away: it counts from now.
    age(&conn, message, 400);
    conn.execute("UPDATE messages SET folder_id = 2 WHERE id = ?1", [message])
        .unwrap();
    let thirty_days_ago = now_ms() - 30 * DAY;
    assert!(
        old_mail(&conn, roles::TRASH, thirty_days_ago, 10)
            .unwrap()
            .is_empty()
    );
    // Forty days on, it goes.
    age(&conn, message, 40);
    assert_eq!(
        old_mail(&conn, roles::TRASH, thirty_days_ago, 10)
            .unwrap()
            .len(),
        1
    );
    assert!(
        old_mail(&conn, roles::SPAM, thirty_days_ago, 10)
            .unwrap()
            .is_empty()
    );
    // Other changes keep the time.
    conn.execute("UPDATE messages SET is_read = 1 WHERE id = ?1", [message])
        .unwrap();
    assert_eq!(
        old_mail(&conn, roles::TRASH, thirty_days_ago, 10)
            .unwrap()
            .len(),
        1
    );
    // Starred mail stays.
    conn.execute(
        "UPDATE messages SET is_starred = 1 WHERE id = ?1",
        [message],
    )
    .unwrap();
    assert!(
        old_mail(&conn, roles::TRASH, thirty_days_ago, 10)
            .unwrap()
            .is_empty()
    );
}

/// Thousands of deletions can fail one after another, each in a write that
/// others wait for.
#[test]
fn a_failed_deletion_looks_only_at_the_refusals_of_its_account() {
    let conn = conn();
    assert!(!refused_before(&conn, 1).unwrap());
    let fail = |kind: &str, error: &str| {
        conn.execute(
            "INSERT INTO pending_actions
               (account_id, kind, payload, state, last_error, created_at, finished_at)
             VALUES (1, ?1, '{}', 'failed', ?2, 1, 1)",
            params![kind, error],
        )
        .unwrap();
    };
    let refusal = format!("imap error: {}", crate::imap::NO_SAFE_DELETION);
    fail("delete_permanently", "imap error: something else");
    fail("remove_transferred", &refusal);
    assert!(!refused_before(&conn, 1).unwrap());
    fail("delete_permanently", &refusal);
    assert!(refused_before(&conn, 1).unwrap());
    assert!(!refused_before(&conn, 2).unwrap());
    let mut plan = conn
        .prepare(&format!("EXPLAIN QUERY PLAN {REFUSED_BEFORE}"))
        .unwrap();
    let plan = plan
        .query_map(params![1, "x"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
        .join("\n");
    assert!(plan.contains("(account_id=? AND state=?)"), "{plan}");
}

/// What a server refused says nothing of the one the account moves to.
#[test]
fn an_account_on_another_server_has_its_old_mail_deleted_again() {
    let conn = conn();
    let refuse = |account: i64| {
        conn.execute(
            "INSERT INTO pending_actions
               (account_id, kind, payload, state, last_error, created_at, finished_at)
             VALUES (?1, 'delete_permanently', '{}', 'failed', ?2, 1, 1)",
            params![
                account,
                format!("imap error: {}", crate::imap::NO_SAFE_DELETION)
            ],
        )
        .unwrap();
    };
    refuse(1);
    let config = repo::accounts::get_config(&conn, 1).unwrap().unwrap();
    let edit = |incoming_host: &str| {
        let account = repo::accounts::NewAccount {
            email: &config.email,
            display_name: None,
            avatar_url: None,
            provider: config.provider,
            auth_kind: config.auth_kind,
            mail_protocol: config.mail_protocol,
            username: &config.username,
            jmap_url: "",
            jmap_account_id: None,
            ews_url: "",
            incoming_host,
            incoming_port: config.incoming_port,
            smtp_host: &config.smtp_host,
            smtp_port: config.smtp_port,
        };
        repo::accounts::update_password(&conn, 1, &account).unwrap();
        keeps_old_mail(&conn).unwrap()
    };
    // A new password changes nothing.
    assert_eq!(edit(&config.incoming_host), [1]);
    assert!(edit("imap.new.test.dev").is_empty());
}

#[test]
fn a_shared_mailbox_keeps_its_old_mail() {
    let conn = conn();
    let (thread, message) = testutil::seed_message(&conn, "a@example.com", "Old", false);
    conn.execute("UPDATE messages SET folder_id = 2 WHERE id = ?1", [message])
        .unwrap();
    age(&conn, message, 40);
    let old = || old_mail(&conn, roles::TRASH, now_ms() - 30 * DAY, 10).unwrap();
    assert_eq!(old(), [(message, thread)]);
    testutil::share_account(&conn, 1);
    assert!(old().is_empty());
}

#[test]
fn a_folder_a_message_stays_in_keeps_its_time() {
    let conn = conn();
    let (thread, message) = testutil::seed_message(&conn, "a@example.com", "Labeled", false);
    repo::gmail::set_message_folders(&conn, message, &[1, 2]).unwrap();
    let since = |folder: i64| -> Option<i64> {
        conn.query_row(
            "SELECT since FROM message_folders WHERE message_id = ?1 AND folder_id = ?2",
            params![message, folder],
            |row| row.get(0),
        )
        .unwrap()
    };
    assert!(since(2).is_some());
    let long_ago = now_ms() - 40 * DAY;
    conn.execute(
        "UPDATE message_folders SET since = ?2 WHERE message_id = ?1",
        params![message, long_ago],
    )
    .unwrap();
    // A sync that names the same folders and one more changes only that one.
    repo::gmail::set_message_folders(&conn, message, &[1, 2, 4]).unwrap();
    assert_eq!(since(2), Some(long_ago));
    assert!(since(4).unwrap() > long_ago);
    assert_eq!(
        old_mail(&conn, roles::TRASH, now_ms() - 30 * DAY, 10).unwrap(),
        [(message, thread)]
    );
    // Out of Trash and back, it counts from then.
    repo::gmail::set_message_folders(&conn, message, &[1]).unwrap();
    repo::gmail::set_message_folders(&conn, message, &[1, 2]).unwrap();
    assert!(since(2).unwrap() > long_ago);
    assert!(
        old_mail(&conn, roles::TRASH, now_ms() - 30 * DAY, 10)
            .unwrap()
            .is_empty()
    );
}

/// Old mail in Trash on its way to another account stays until its copy is
/// there.
#[test]
fn mail_being_moved_to_another_account_stays_in_trash() {
    let conn = conn();
    let (thread, message) = testutil::seed_message(&conn, "a@example.com", "Old", false);
    conn.execute("UPDATE messages SET folder_id = 2 WHERE id = ?1", [message])
        .unwrap();
    age(&conn, message, 40);
    let transfer = repo::transfers::NewTransfer {
        source_message_id: message,
        source_account_id: 1,
        target_folder_id: 4,
        is_move: true,
        rfc_message_id: None,
        seen: true,
        flagged: false,
        received_at: None,
    };
    let id = repo::transfers::insert(&conn, &transfer, 0)
        .unwrap()
        .unwrap();
    let old = || old_mail(&conn, roles::TRASH, now_ms() - 30 * DAY, 10).unwrap();
    assert!(old().is_empty());
    repo::transfers::advance(&conn, id, repo::transfers::Stage::Upload, None).unwrap();
    assert!(old().is_empty());
    repo::transfers::advance(&conn, id, repo::transfers::Stage::Remove, None).unwrap();
    assert_eq!(old(), [(message, thread)]);
}

async fn start_core(directory: &std::path::Path) -> Core {
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        directory.join("credentials.json"),
    ));
    Core::start_mail_ui_with_credentials(Paths::for_tests(directory), credentials)
        .await
        .unwrap()
}

/// Old mail in a folder that somebody makes the Junk folder has the whole
/// time there, however often the folder list is read meanwhile.
#[tokio::test]
async fn mail_in_a_folder_made_junk_counts_from_then() {
    const LISTS: &str = "Lists";
    async fn read_folder_list(core: &Core) {
        let read = core.db.write(|conn| {
            let tx = conn.transaction()?;
            repo::folders::upsert(&tx, 1, LISTS, Some("/"), None)?;
            repo::folders::upsert(&tx, 1, "Junk", Some("/"), Some(roles::SPAM))?;
            let config = repo::accounts::get_config(&tx, 1)?.unwrap();
            repo::folders::apply_chosen_roles(&tx, 1, &config.settings.folder_roles)?;
            tx.commit()?;
            Ok(())
        });
        read.await.unwrap();
    }
    async fn junk_since(core: &Core) -> Option<i64> {
        let since = core.db.read(|conn| {
            let sql = "SELECT role_since FROM folders WHERE path = ?1 AND role = 'spam'";
            Ok(conn.query_row(sql, [LISTS], |row| row.get(0))?)
        });
        since.await.unwrap()
    }
    async fn chosen_for(core: &Core, days: i64) -> i64 {
        let since = now_ms() - days * DAY;
        let write = core.db.write(move |conn| {
            let sql = "UPDATE folders SET role_since = ?2 WHERE path = ?1";
            conn.execute(sql, params![LISTS, since])?;
            Ok(())
        });
        write.await.unwrap();
        since
    }

    let directory = tempfile::tempdir().unwrap();
    let core = start_core(directory.path()).await;
    let seeded = core.db.write(|conn| {
        testutil::seed_account(conn);
        Ok(())
    });
    seeded.await.unwrap();
    read_folder_list(&core).await;
    let lists = core.db.write(|conn| {
        let lists = repo::folders::upsert(conn, 1, LISTS, Some("/"), None)?;
        let (_, message) = testutil::seed_message(conn, "a@example.com", "Old", false);
        conn.execute(
            "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
            params![message, lists],
        )?;
        age(conn, message, 1000);
        Ok(lists)
    });
    let lists = lists.await.unwrap();
    core.set_folder_cleanup(0, 30).await.unwrap();
    let choose = |folder| core.set_account_folder_role(1, roles::SPAM.into(), folder);

    choose(Some(lists)).await.unwrap();
    assert!(junk_since(&core).await.is_some());
    assert_eq!(core.empty_old_mail().await.unwrap(), 0);
    let since = chosen_for(&core, 29).await;
    for _ in 0..10 {
        read_folder_list(&core).await;
    }
    assert_eq!(junk_since(&core).await, Some(since));
    assert_eq!(core.empty_old_mail().await.unwrap(), 0);

    // Taken back and made again, the choice begins anew.
    let since = chosen_for(&core, 31).await;
    choose(None).await.unwrap();
    choose(Some(lists)).await.unwrap();
    assert!(junk_since(&core).await.unwrap() > since);
    assert_eq!(core.empty_old_mail().await.unwrap(), 0);

    chosen_for(&core, 31).await;
    read_folder_list(&core).await;
    assert_eq!(core.empty_old_mail().await.unwrap(), 1);
}

#[tokio::test]
async fn trash_and_junk_lose_what_sat_there_longer_than_set() {
    let directory = tempfile::tempdir().unwrap();
    let core = start_core(directory.path()).await;
    let (old, recent, junk) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute(
                "INSERT INTO folders (id, account_id, path, role) VALUES
                   (2, 1, 'Trash', 'trash'), (3, 1, 'Junk', 'spam')",
                [],
            )?;
            let mut ids = Vec::new();
            for (subject, folder, days) in [("Old", 2, 40), ("Recent", 2, 3), ("Junk", 3, 40)] {
                let (_, message) = testutil::seed_message(conn, "a@example.com", subject, false);
                conn.execute(
                    "UPDATE messages SET folder_id = ?2 WHERE id = ?1",
                    params![message, folder],
                )?;
                conn.execute(
                    "UPDATE messages SET folder_since = ?2 WHERE id = ?1",
                    params![message, now_ms() - days * DAY],
                )?;
                ids.push(message);
            }
            Ok((ids[0], ids[1], ids[2]))
        })
        .await
        .unwrap();
    // Nothing set, nothing goes.
    assert_eq!(core.empty_old_mail().await.unwrap(), 0);
    core.set_folder_cleanup(30, 0).await.unwrap();
    let queued = |message: i64| {
        let db = core.db.clone();
        async move {
            db.read(move |conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pending_actions
                     WHERE message_id = ?1 AND kind = 'delete_permanently')",
                    [message],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap()
        }
    };
    assert!(queued(old).await);
    assert!(!queued(recent).await);
    assert!(!queued(junk).await, "Junk is kept for ever");
    // Asked again, nothing goes twice.
    assert_eq!(core.empty_old_mail().await.unwrap(), 0);
    core.set_folder_cleanup(30, 30).await.unwrap();
    assert!(queued(junk).await);
    // The user isn't told should the server refuse one.
    let made = core.db.read(|conn| Ok(testutil::queued(conn))).await;
    let deletion = || ("delete_permanently".to_owned(), true);
    assert_eq!(made.unwrap(), [deletion(), deletion()]);
    let settings = core
        .db
        .read(|conn| repo::settings::get(conn))
        .await
        .unwrap();
    assert_eq!(
        (
            settings.empty_trash_after_days,
            settings.empty_junk_after_days
        ),
        (30, 30)
    );
}

/// The syncs of these accounts forget none themselves (#1338).
#[tokio::test]
async fn finished_actions_go_after_a_week_with_every_kind_of_account() {
    let directory = tempfile::tempdir().unwrap();
    let core = start_core(directory.path()).await;
    let recent = core
        .db
        .write(|conn| {
            let mut recent = Vec::new();
            for (account_id, protocol, provider, auth_kind, ews_url) in [
                (1, "gmail", "gmail", "oauth2", ""),
                (2, "jmap", "generic", "password", ""),
                (3, "exchange", "generic", "password", "https://example.com/ews"),
                (4, "graph", "microsoft", "oauth2", ""),
            ] {
                conn.execute(
                    "INSERT INTO accounts
                       (id, email, mail_protocol, provider, auth_kind, ews_url, username,
                        incoming_host, incoming_port, smtp_host, smtp_port, settings_json,
                        created_at)
                     VALUES (?1, ?2 || '@example.com', ?2, ?3, ?4, ?5, 'me', '', 0, '', 0, '{}', 0)",
                    params![account_id, protocol, provider, auth_kind, ews_url],
                )?;
                for days in [8, 6] {
                    conn.execute(
                        "INSERT INTO pending_actions
                           (account_id, kind, state, created_at, finished_at)
                         VALUES (?1, 'mark_read', 'done', ?2, ?2)",
                        params![account_id, now_ms() - days * DAY],
                    )?;
                    if days == 6 {
                        recent.push(conn.last_insert_rowid());
                    }
                }
            }
            Ok(recent)
        })
        .await
        .unwrap();

    core.clean_up().await;

    let left: Vec<i64> = core
        .db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT id FROM pending_actions ORDER BY id")?;
            let ids = stmt.query_map([], |row| row.get(0))?;
            Ok(ids.collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap();
    assert_eq!(left, recent);
}
