//! Mail against a real Stalwart or Cyrus. Opt-in, as the contacts' and the
//! calendars' tests: it needs a disposable account of one on loopback, named
//! by FLECTAR_CONTACTS_TEST_URL, FLECTAR_CONTACTS_TEST_USER and
//! FLECTAR_CONTACTS_TEST_PASSWORD (see `real_server`), that sends from an
//! address of its own, and it never runs in CI. Cyrus gives an account an
//! address only in a domain other than the server's default.

use super::*;

/// What a mail call of `c` answers, which must not fail.
async fn on_mail(c: &ConnectedClient, method: &str, arguments: Value) -> Value {
    let using = [
        "urn:ietf:params:jmap:core",
        "urn:ietf:params:jmap:mail",
        "urn:ietf:params:jmap:submission",
    ];
    match c
        .calls(&using, vec![(method, arguments)])
        .await
        .unwrap()
        .pop()
    {
        Some(client::Answer::Done(answer)) => answer,
        other => panic!("{method}: {other:?}"),
    }
}

/// A message sent from here goes out, and the server and this device both
/// keep it in Sent, no longer a draft. Cyrus, which Fastmail runs, takes a
/// keyword off only with null (#876).
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_files_sent_mail_in_sent() {
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_USER",
        "FLECTAR_CONTACTS_TEST_PASSWORD",
    );
    let c = client::connect_with(&user, &user, &password, &url, None)
        .await
        .unwrap();
    let (_dir, ctx, config) = fixture().await;
    persist_session(&ctx, config.id, &c).await.unwrap();
    sync_mailboxes(&ctx, config.id, &c).await.unwrap();
    let identities = on_mail(
        &c,
        "Identity/get",
        json!({"accountId": c.account_id, "ids": null}),
    )
    .await;
    let from = identities["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|identity| identity["email"].as_str())
        .find(|email| !email.is_empty() && !email.starts_with("*@"))
        .unwrap_or_else(|| panic!("no address to send from: {identities:#}"))
        .to_owned();

    // A draft written here, sent as it is.
    let message_id = format!("sent-{}@flectar.test", now_ms());
    let draft = ctx
        .db
        .write(move |conn| {
            let drafts = repo::folders::by_jmap_role(conn, 1, roles::DRAFTS)?.unwrap();
            conn.execute(
                "INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                 VALUES (40, 1, 'plans', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, to_json, bcc_json, date, is_read, is_draft,
                                       body_state)
                 VALUES (40, 1, ?1, ?2, 'Plans', ?3,
                         '[{\"name\":\"Alice\",\"email\":\"alice@example.test\"}]', '[]',
                         ?4, 1, 1, 'cached')",
                params![drafts.id, message_id, from, now_ms()],
            )?;
            let draft = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, 'See you then.')",
                [draft],
            )?;
            Ok(draft)
        })
        .await
        .unwrap();
    let send = send_of(&ctx, draft, json!({})).await;
    execute_actions(&ctx, &config, &c).await.unwrap();
    let (state, error) = ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, last_error FROM pending_actions WHERE id = ?1",
                [send],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(state, "done", "{error:?}");

    // The server keeps it in Sent, no longer a draft.
    let (remote, sent) = ctx
        .db
        .read(move |conn| {
            let remote = repo::messages::get_row(conn, draft)?.and_then(|row| row.jmap_id);
            let sent = repo::folders::by_jmap_role(conn, 1, roles::SENT)?
                .and_then(|folder| folder.jmap_id);
            Ok((remote.unwrap(), sent.unwrap()))
        })
        .await
        .unwrap();
    let kept = on_mail(
        &c,
        "Email/get",
        json!({"accountId": c.account_id, "ids": [remote], "properties": ["mailboxIds", "keywords"]}),
    )
    .await;
    let email = &kept["list"][0];
    assert_eq!(email["mailboxIds"], json!({ sent: true }), "{kept:#}");
    assert!(email["keywords"].get("$draft").is_none(), "{kept:#}");

    // So does this device after the next sync.
    run_sync(&ctx, &config, &c).await.unwrap();
    assert_eq!(
        folder_role_of(&ctx, draft).await.as_deref(),
        Some(roles::SENT)
    );
    assert!(!is_draft(&ctx, draft).await);
}
