//! Conversations ignored here or in another program, as JMAP servers keep them
//! (RFC 9979 section 7.6).

use super::filing_tests::{ARCHIVE, INBOX, filed, run_due};
use super::*;

pub(super) async fn thread_of(ctx: &SyncCtx, id: &str) -> i64 {
    let id = id.to_owned();
    ctx.db
        .read(move |conn| Ok(repo::messages::by_jmap_id(conn, 1, &id)?.unwrap()))
        .await
        .unwrap()
        .thread_id
        .unwrap()
}

/// The names of the messages whose conversations are ignored.
pub(super) async fn ignored(ctx: &SyncCtx) -> Vec<String> {
    ctx.db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT message_id FROM ignored_message_ids ORDER BY 1")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

/// Another program sets the keywords of Email `id`.
fn mark(mock: &Mock, id: &str, keywords: Value) {
    mock.places.lock().unwrap().get_mut(id).unwrap()["keywords"] = keywords;
    let log = mock.mail_log.as_ref().unwrap();
    log.lock().unwrap().push((id.to_owned(), Change::Updated));
}

#[tokio::test]
async fn an_ignored_conversation_is_muted_on_the_server_and_its_new_mail_read() {
    let late = Arc::new(std::sync::Mutex::new(Vec::new()));
    let server = MockJmap {
        imported: Some(late.clone()),
        ..MockJmap::default()
    };
    let (_dir, ctx, config, mock) = filed(server, &[("E1", &[INBOX])]).await;
    let thread = thread_of(&ctx, "E1").await;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            crate::ignored_mail::ignore_thread(&tx, thread, &mut Default::default())?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    run_due(&ctx, &config, &mock).await;
    let keywords = |id: &str| mock.places.lock().unwrap()[id]["keywords"].clone();
    assert_eq!(keywords("E1"), json!({"$muted": true}));

    // The first is in a conversation of its own there, as its subject is new.
    // The last one has the keyword from the server when it arrives.
    for (id, thread, has) in [
        ("E2", "thread-E2", json!({})),
        ("E3", "thread-E1", json!({})),
        ("E4", "thread-E1", json!({"$muted": true})),
    ] {
        let mut answer = in_mailboxes(email(id, thread), &[ARCHIVE]);
        answer["references"] = json!(["E1@mail.example"]);
        answer["keywords"] = has.clone();
        let place = json!({"mailboxIds": answer["mailboxIds"], "keywords": has});
        mock.places.lock().unwrap().insert(id.to_owned(), place);
        late.lock().unwrap().push(answer);
        let log = mock.mail_log.as_ref().unwrap();
        log.lock().unwrap().push((id.to_owned(), Change::Created));
        run_sync(&ctx, &config, &mock.connected).await.unwrap();
        run_due(&ctx, &config, &mock).await;
    }
    assert_eq!(keywords("E2"), json!({"$muted": true, "$seen": true}));
    // This one's conversation has the keyword already.
    assert_eq!(keywords("E3"), json!({"$seen": true}));
    assert_eq!(keywords("E4"), json!({"$muted": true, "$seen": true}));
    mock.task.abort();
}

#[tokio::test]
async fn muted_on_the_server_is_ignored_here_until_it_is_taken_off() {
    let mail: [(&str, &[&str]); 2] = [("E1", &[INBOX]), ("E2", &[INBOX])];
    let (_dir, ctx, config, mock) = filed(MockJmap::default(), &mail).await;
    mark(&mock, "E1", json!({"$muted": true}));
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(ignored(&ctx).await, ["E1@mail.example"]);
    mark(&mock, "E1", json!({}));
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert!(ignored(&ctx).await.is_empty());

    // A sync that starts over can't tell who took it off, or whether.
    mark(&mock, "E1", json!({"$muted": true}));
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    mark(&mock, "E1", json!({}));
    ctx.db
        .write(|conn| {
            conn.execute("DELETE FROM jmap_sync_state", [])?;
            Ok(())
        })
        .await
        .unwrap();
    run_sync(&ctx, &config, &mock.connected).await.unwrap();
    assert_eq!(ignored(&ctx).await, ["E1@mail.example"]);
    mock.task.abort();
}
