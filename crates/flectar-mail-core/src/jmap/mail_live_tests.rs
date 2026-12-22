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

/// The id of what `method` makes of `object`.
async fn created(c: &ConnectedClient, method: &str, object: Value) -> String {
    let create = json!({"accountId": c.account_id, "create": {"new": object}});
    let made = on_mail(c, method, create).await;
    match made["created"]["new"]["id"].as_str() {
        Some(id) => id.to_owned(),
        None => panic!("{method}: {made:#}"),
    }
}

/// The mailbox with `role`, made when the server has none.
async fn mailbox_with(c: &ConnectedClient, role: &str) -> String {
    let every = json!({"accountId": c.account_id, "ids": null});
    let mailboxes = on_mail(c, "Mailbox/get", every).await;
    let found = mailboxes["list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|mailbox| mailbox["role"] == role);
    match found {
        Some(mailbox) => mailbox["id"].as_str().unwrap().to_owned(),
        None => created(c, "Mailbox/set", json!({"name": role, "role": role})).await,
    }
}

/// A mailbox of its own for a test.
async fn new_mailbox(c: &ConnectedClient, name: &str) -> String {
    let name = format!("{name} {}", now_ms());
    created(c, "Mailbox/set", json!({"name": name})).await
}

/// A new message in `mailboxes`.
async fn new_mail(c: &ConnectedClient, mailboxes: &[&str]) -> String {
    let mail = json!({
        "keywords": {"$seen": true}, "from": [{"email": "alice@example.test"}],
        "subject": "Plans", "bodyValues": {"text": {"value": "See you then."}},
        "textBody": [{"partId": "text", "type": "text/plain"}]
    });
    created(c, "Email/set", in_mailboxes(mail, mailboxes)).await
}

/// The mailboxes the server has Email `id` in. None once it's destroyed.
async fn there(c: &ConnectedClient, id: &str) -> Vec<String> {
    let get = json!({"accountId": c.account_id, "ids": [id], "properties": ["mailboxIds"]});
    let answer = on_mail(c, "Email/get", get).await;
    let mut mailboxes: Vec<_> = answer["list"][0]["mailboxIds"]
        .as_object()
        .into_iter()
        .flat_map(|mailboxes| mailboxes.keys().cloned())
        .collect();
    mailboxes.sort();
    mailboxes
}

/// Emptying Trash destroys mail that is only there. Mail in another mailbox
/// too only leaves Trash (RFC 8621 section 4.6), here as on the server.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_keeps_mail_that_is_elsewhere_when_trash_is_emptied() {
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_USER",
        "FLECTAR_CONTACTS_TEST_PASSWORD",
    );
    let c = client::connect_with(&user, &user, &password, &url, None)
        .await
        .unwrap();
    let trash = mailbox_with(&c, "trash").await;
    let project = new_mailbox(&c, "Project").await;
    let only = new_mail(&c, &[&trash]).await;
    let both = new_mail(&c, &[&trash, &project]).await;

    let (_dir, ctx, config) = fixture().await;
    persist_session(&ctx, config.id, &c).await.unwrap();
    sync_mailboxes(&ctx, config.id, &c).await.unwrap();
    run_sync(&ctx, &config, &c).await.unwrap();
    assert_eq!(filing_tests::here(&ctx, &only).await, [trash]);
    let emptied = filing_tests::empty_trash(&ctx).await;
    execute_actions(&ctx, &config, &c).await.unwrap();
    assert_eq!(action(&ctx, emptied).await.0, "done");

    assert!(there(&c, &only).await.is_empty());
    assert_eq!(there(&c, &both).await, std::slice::from_ref(&project));
    // The next sync has nothing to put right.
    for _ in 0..2 {
        assert!(filing_tests::here(&ctx, &only).await.is_empty());
        assert_eq!(
            filing_tests::here(&ctx, &both).await,
            std::slice::from_ref(&project)
        );
        run_sync(&ctx, &config, &c).await.unwrap();
    }
}

/// A move or copy that waited changes only the mailboxes it is about: what
/// another app did to the others meanwhile stays.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_keeps_what_another_app_did_while_a_move_waited() {
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_USER",
        "FLECTAR_CONTACTS_TEST_PASSWORD",
    );
    let c = client::connect_with(&user, &user, &password, &url, None)
        .await
        .unwrap();
    let mailboxes = [
        mailbox_with(&c, "inbox").await,
        mailbox_with(&c, "archive").await,
        mailbox_with(&c, "trash").await,
        new_mailbox(&c, "Project").await,
        new_mailbox(&c, "Receipts").await,
        new_mailbox(&c, "Deleted").await,
    ];
    let [inbox, archive, trash, project, receipts, deleted] =
        mailboxes.each_ref().map(String::as_str);
    // Where mail is, what is done to it here, where another app files it
    // before that goes out, and where it is then.
    let archived = (ActionKind::Archive, None, None);
    let cases: [(&[&str], _, &[&str], &[&str]); 7] = [
        (&[inbox], archived, &[inbox, project], &[archive, project]),
        // It left the Inbox there, or was archived there as well.
        (&[inbox], archived, &[project], &[archive, project]),
        (&[inbox], archived, &[archive], &[archive]),
        // It was thrown away there.
        (&[inbox], archived, &[trash], &[archive]),
        (
            &[inbox],
            (ActionKind::Copy, Some(receipts), None),
            &[inbox, project],
            &[inbox, project, receipts],
        ),
        (
            &[inbox],
            (ActionKind::Trash, None, None),
            &[inbox, project],
            &[trash],
        ),
        // The mailbox this one leaves is deleted there.
        (
            &[inbox, deleted],
            (ActionKind::Move, Some(receipts), Some(deleted)),
            &[inbox],
            &[inbox, receipts],
        ),
    ];
    let mut mail = Vec::new();
    for (before, what, meanwhile, after) in cases {
        let mut after = after.to_vec();
        after.sort();
        mail.push((new_mail(&c, before).await, what, meanwhile, after));
    }

    let (_dir, ctx, config) = fixture().await;
    persist_session(&ctx, config.id, &c).await.unwrap();
    sync_mailboxes(&ctx, config.id, &c).await.unwrap();
    run_sync(&ctx, &config, &c).await.unwrap();
    let (mut queued, mut update) = (Vec::new(), json!({}));
    for (id, (kind, target, source), meanwhile, _) in &mail {
        queued.push(filing_tests::act(&ctx, id, *kind, (*target, *source)).await);
        update[id] = in_mailboxes(json!({}), meanwhile);
    }
    let refiled = json!({"accountId": c.account_id, "update": update});
    let refiled = on_mail(&c, "Email/set", refiled).await;
    assert_eq!(
        refiled["updated"].as_object().map(|updated| updated.len()),
        Some(mail.len()),
        "{refiled:#}"
    );
    let destroy = json!({"accountId": c.account_id, "destroy": [deleted]});
    let destroyed = on_mail(&c, "Mailbox/set", destroy).await;
    assert_eq!(destroyed["destroyed"], json!([deleted]), "{destroyed:#}");

    // Cyrus refuses to hear of a mailbox that is gone, so that one waits for
    // its next try. By then a pass has read the mailboxes, and no longer
    // names it.
    execute_actions(&ctx, &config, &c).await.unwrap();
    sync_mailboxes(&ctx, config.id, &c).await.unwrap();
    ctx.db
        .write(|conn| {
            let due = "UPDATE pending_actions SET not_before = 0 WHERE state = 'pending'";
            Ok(conn.execute(due, [])?)
        })
        .await
        .unwrap();
    execute_actions(&ctx, &config, &c).await.unwrap();
    for (queued, (id, what, meanwhile, after)) in queued.into_iter().zip(&mail) {
        assert_eq!(action(&ctx, queued).await.0, "done", "{what:?}");
        assert_eq!(there(&c, id).await, *after, "{what:?}, {meanwhile:?}");
    }
    run_sync(&ctx, &config, &c).await.unwrap();
    for (id, what, _, after) in &mail {
        assert_eq!(filing_tests::here(&ctx, id).await, *after, "{what:?}");
    }
}
