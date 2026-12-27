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

/// An address that the account sends from.
async fn sender(c: &ConnectedClient) -> String {
    let every = json!({"accountId": c.account_id, "ids": null});
    let identities = on_mail(c, "Identity/get", every).await;
    identities["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|identity| identity["email"].as_str())
        .find(|email| !email.is_empty() && !email.starts_with("*@"))
        .unwrap_or_else(|| panic!("no address to send from: {identities:#}"))
        .to_owned()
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
    let from = sender(&c).await;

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

/// `$muted` both ways (RFC 9979 section 7.6): an ignored conversation has it,
/// and what is taken off there ends the choice here.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_keeps_ignored_conversations_muted() {
    use super::mute_tests::{ignored, thread_of};
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_USER",
        "FLECTAR_CONTACTS_TEST_PASSWORD",
    );
    let c = client::connect_with(&user, &user, &password, &url, None)
        .await
        .unwrap();
    let (_dir, ctx, config) = fixture().await;
    persist_session(&ctx, config.id, &c).await.unwrap();
    let inbox = mailbox_with(&c, "inbox").await;
    let lists = new_mailbox(&c, "Lists").await;
    sync_mailboxes(&ctx, config.id, &c).await.unwrap();
    let plans = format!("plans-{}@flectar.test", now_ms());
    let answer = async |name: &str, subject: &str, answers: &[&str]| {
        let mail = json!({
            "messageId": [name], "references": answers, "inReplyTo": answers,
            "from": [{"email": "sam@example.test"}], "subject": subject,
            "bodyValues": {"text": {"value": "See you then."}},
            "textBody": [{"partId": "text", "type": "text/plain"}]
        });
        created(&c, "Email/set", in_mailboxes(mail, &[&lists])).await
    };
    let settle = async || {
        run_sync(&ctx, &config, &c).await.unwrap();
        while execute_actions(&ctx, &config, &c).await.unwrap() {}
        run_sync(&ctx, &config, &c).await.unwrap();
    };
    let marks = async |id: &str| {
        let get = json!({"accountId": c.account_id, "ids": [id], "properties": ["keywords"]});
        let keywords = on_mail(&c, "Email/get", get).await["list"][0]["keywords"].clone();
        ["$muted", "$seen"].map(|keyword| keywords[keyword] == true)
    };
    let mail = json!({
        "messageId": [&plans], "from": [{"email": "sam@example.test"}], "subject": "Plans",
        "keywords": {"$seen": true}, "bodyValues": {"text": {"value": "Friday?"}},
        "textBody": [{"partId": "text", "type": "text/plain"}]
    });
    let first = created(&c, "Email/set", in_mailboxes(mail, &[&inbox])).await;
    settle().await;
    let thread = thread_of(&ctx, &first).await;
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            crate::ignored_mail::ignore_thread(&tx, thread, &mut Default::default())?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    settle().await;
    assert_eq!(marks(&first).await, [true, true]);

    // An answer in another mailbox and under a new subject.
    let one = format!("one-{plans}");
    let second = answer(&one, "Somewhere else", &[&plans]).await;
    settle().await;
    assert_eq!(marks(&second).await, [true, true]);

    // Both are deleted for good, and the next answer is still quiet.
    let destroy = json!({"accountId": c.account_id, "destroy": [first, second]});
    on_mail(&c, "Email/set", destroy).await;
    settle().await;
    assert!(filing_tests::here(&ctx, &second).await.is_empty());
    let two = format!("two-{plans}");
    let third = answer(&two, "Once more", &[&one]).await;
    settle().await;
    assert_eq!(marks(&third).await, [true, true]);

    // Another program ends it, and later ignores the conversation again.
    let mute = async |muted: Value| {
        let update = json!({
            "accountId": c.account_id, "update": {&third: {"keywords/$muted": muted}}
        });
        on_mail(&c, "Email/set", update).await;
        settle().await;
    };
    mute(Value::Null).await;
    assert!(!ignored(&ctx).await.contains(&two));
    let heard = answer(&format!("three-{plans}"), "Once more", &[&two]).await;
    settle().await;
    assert_eq!(marks(&heard).await, [false, false]);
    mute(json!(true)).await;
    assert!(ignored(&ctx).await.contains(&two));
    let quiet = answer(&format!("four-{plans}"), "Once more", &[&two]).await;
    settle().await;
    assert!(marks(&quiet).await[1]);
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

/// Lets the user of `reader` do what `rights` name with a mailbox of the
/// user of `sharer`, or without any no longer see it.
async fn share(sharer: &ConnectedClient, reader: &ConnectedClient, mailbox: &str, rights: &[&str]) {
    let mut using = vec!["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"];
    // Cyrus shares mail with the first, and Stalwart with the second.
    using.extend(
        [
            "urn:ietf:params:jmap:mail:share",
            "urn:ietf:params:jmap:principals",
        ]
        .into_iter()
        .filter(|capability| sharer.client.session().has_capability(capability)),
    );
    let rights = match rights {
        [] => Value::Null,
        rights => [
            "mayReadItems",
            "mayAddItems",
            "mayRemoveItems",
            "maySetSeen",
            "maySetKeywords",
            "mayCreateChild",
            "mayDelete",
        ]
        .into_iter()
        .map(|right| (right.to_owned(), json!(rights.contains(&right))))
        .collect::<serde_json::Map<_, _>>()
        .into(),
    };
    let update = json!({mailbox: {format!("shareWith/{}", reader.account_id): rights}});
    let arguments = json!({"accountId": sharer.account_id, "update": update});
    let answers = sharer
        .calls(&using, vec![("Mailbox/set", arguments)])
        .await
        .unwrap();
    assert!(
        matches!(&answers[..], [client::Answer::Done(answer)]
            if answer["updated"].get(mailbox).is_some()),
        "{answers:?}"
    );
}

/// The subject of each message here, and the mailbox it is at home in.
async fn filed_here(ctx: &SyncCtx) -> Vec<(String, String)> {
    ctx.db
        .read(|conn| {
            Ok(conn
                .prepare(
                    "SELECT m.subject, f.jmap_id FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.jmap_id IS NOT NULL ORDER BY m.subject",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

/// Mail another user shares opens here as far as they share it, and follows
/// as they share more of it and less (#1293). They are named by
/// FLECTAR_CONTACTS_TEST_OTHER_USER and FLECTAR_CONTACTS_TEST_OTHER_PASSWORD.
#[tokio::test]
#[ignore = "needs two disposable Stalwart or Cyrus accounts on loopback"]
async fn real_server_shares_some_of_an_account() {
    let (url, user, password) = real_server(
        "FLECTAR_CONTACTS_TEST_USER",
        "FLECTAR_CONTACTS_TEST_PASSWORD",
    );
    let (_, other, other_password) = real_server(
        "FLECTAR_CONTACTS_TEST_OTHER_USER",
        "FLECTAR_CONTACTS_TEST_OTHER_PASSWORD",
    );
    let sign_in = async || {
        client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap()
    };
    let reader = sign_in().await;
    let sharer = client::connect_with(&other, &other, &other_password, &url, None)
        .await
        .unwrap();
    let account = sharer.account_id.clone();
    let inbox = mailbox_with(&sharer, "inbox").await;
    let trash = mailbox_with(&sharer, "trash").await;
    let later = new_mailbox(&sharer, "Later").await;
    let private = new_mailbox(&sharer, "Private").await;
    let reports = json!({"name": "Reports", "parentId": private});
    let reports = created(&sharer, "Mailbox/set", reports).await;
    let mail = async |subject: &str, mailboxes: &[&str]| {
        let mail = json!({
            "from": [{"email": "alice@example.test"}], "subject": subject,
            "bodyValues": {"text": {"value": "See you then."}},
            "textBody": [{"partId": "text", "type": "text/plain"}]
        });
        created(&sharer, "Email/set", in_mailboxes(mail, mailboxes)).await
    };
    let deleted = mail("deleted", &[&inbox]).await;
    let moved = mail("moved", &[&inbox, &private]).await;
    mail("old", &[&later]).await;
    mail("report", &[&reports]).await;
    let taken_back = mail("taken back", &[&inbox]).await;

    // To be read alone, it opens, but doesn't send.
    const READ: &[&str] = &["mayReadItems"];
    share(&sharer, &reader, &inbox, READ).await;
    share(&sharer, &reader, &reports, READ).await;
    let listed = client::other_mail_accounts(&sign_in().await).await;
    let shared = listed.iter().find(|listed| listed.id == account);
    let shared = shared.unwrap_or_else(|| panic!("{listed:?}"));
    assert_eq!(shared.access, client::Access::Reads);
    assert!(shared.address().is_some());
    let open = async || {
        let account = client::SessionAccount::Shared(&account);
        client::connect_as(
            crate::net::proxy::Owner::App,
            &user,
            &user,
            &password,
            &url,
            account,
            &mut None,
        )
        .await
    };
    let c = open().await.unwrap();
    assert!(c.shared && !c.supports_submission);

    let (_dir, ctx, config) = shares_tests::shared_fixture().await;
    persist_session(&ctx, config.id, &c).await.unwrap();
    let shows = async |expected: &[(&str, &str)]| {
        let started = std::time::Instant::now();
        loop {
            shares_tests::pass_over(&ctx, &config, &c).await;
            let here = filed_here(&ctx).await;
            let here = here
                .iter()
                .map(|(subject, mailbox)| (subject.as_str(), mailbox.as_str()))
                .collect::<Vec<_>>();
            if here == expected {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "{here:?} rather than {expected:?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let folder = async |mailbox: &str| {
        let mailbox = mailbox.to_owned();
        ctx.db
            .read(move |conn| repo::folders::by_jmap_id(conn, 1, &mailbox))
            .await
            .unwrap()
    };
    shows(&[
        ("deleted", &inbox),
        ("moved", &inbox),
        ("report", &reports),
        ("taken back", &inbox),
    ])
    .await;
    // The mailbox Reports is in isn't shared. Stalwart leaves it out, and Cyrus
    // lists it without rights, so there it shows and doesn't open.
    let inside = folder(&reports).await.unwrap();
    match folder(&private).await {
        Some(parent) => {
            assert!(!parent.selectable);
            assert_eq!(inside.parent_id, Some(parent.id));
        }
        None => assert_eq!(inside.path, "Reports"),
    }
    let read_only = folder(&inbox).await.unwrap().mail_rights;
    assert!(!read_only.add && !read_only.remove && !read_only.mark_read);
    assert!(!read_only.set_keywords);

    // Mail that is deleted or taken back goes, and a mailbox shared later
    // brings the mail it has.
    on_mail(
        &sharer,
        "Email/set",
        json!({
            "accountId": account, "destroy": [deleted],
            "update": {taken_back: {"mailboxIds": {private.clone(): true}}}
        }),
    )
    .await;
    shows(&[("moved", &inbox), ("report", &reports)]).await;
    share(&sharer, &reader, &later, READ).await;
    shows(&[("moved", &inbox), ("old", &later), ("report", &reports)]).await;

    // Mail moves once the mailboxes allow it, but stays in the one that isn't
    // shared, also when it is thrown away.
    let all = &READ
        .iter()
        .copied()
        .chain([
            "mayAddItems",
            "mayRemoveItems",
            "maySetSeen",
            "maySetKeywords",
        ])
        .collect::<Vec<_>>();
    for mailbox in [&inbox, &trash, &later] {
        share(&sharer, &reader, mailbox, all).await;
    }
    let started = std::time::Instant::now();
    while folder(&later).await.unwrap().mail_rights != MailRights::ALL {
        assert!(started.elapsed() < Duration::from_secs(10));
        tokio::time::sleep(Duration::from_millis(200)).await;
        shares_tests::pass_over(&ctx, &config, &c).await;
    }
    for (kind, target, mailbox) in [
        (ActionKind::Move, Some(later.as_str()), &later),
        (ActionKind::Trash, None, &trash),
    ] {
        let queued = filing_tests::act(&ctx, &moved, kind, (target, None)).await;
        execute_actions(&ctx, &config, &c).await.unwrap();
        assert_eq!(action(&ctx, queued).await.0, "done", "{kind:?}");
        let mut mailboxes = [mailbox.clone(), private.clone()];
        mailboxes.sort();
        assert_eq!(there(&sharer, &moved).await, mailboxes, "{kind:?}");
    }
    // Mail can be filed there from elsewhere too.
    let raw = "From: alice@example.test\r\nSubject: filed\r\n\r\nSee you then.\r\n";
    let blob = c.upload(raw.into(), "message/rfc822").await.unwrap();
    let import = json!({"blobId": blob.blob_id(), "mailboxIds": {later.clone(): true}});
    let import = json!({"accountId": account, "emails": {"filed": import}});
    let imported = on_mail(&c, "Email/import", import).await;
    assert!(imported["created"]["filed"].is_object(), "{imported:#}");
    shows(&[
        ("filed", &later),
        ("moved", &trash),
        ("old", &later),
        ("report", &reports),
    ])
    .await;

    // A mailbox that isn't shared any more takes its mail along, and once
    // none is, the account is gone.
    for mailbox in [&inbox, &trash, &later] {
        share(&sharer, &reader, mailbox, &[]).await;
    }
    shows(&[("report", &reports)]).await;
    share(&sharer, &reader, &reports, &[]).await;
    let gone = open().await.err().unwrap();
    assert!(
        gone.to_string().contains(client::NO_LONGER_SHARED),
        "{gone}"
    );
}

/// A draft here that the server has once and that has forgotten that, as after
/// an upload whose answer was lost.
struct CutOff {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    config: AccountConfig,
    c: ConnectedClient,
    draft: i64,
    message_id: String,
    /// The server's Email of it, and when that was received.
    email: String,
    date: i64,
}

impl CutOff {
    async fn new() -> Self {
        let (url, user, password) = real_server(
            "FLECTAR_CONTACTS_TEST_USER",
            "FLECTAR_CONTACTS_TEST_PASSWORD",
        );
        let c = client::connect_with(&user, &user, &password, &url, None)
            .await
            .unwrap();
        let (dir, ctx, config) = fixture().await;
        persist_session(&ctx, config.id, &c).await.unwrap();
        sync_mailboxes(&ctx, config.id, &c).await.unwrap();
        run_sync(&ctx, &config, &c).await.unwrap();
        let from = sender(&c).await;
        let message_id = format!("cut-{}@flectar.test", crate::mime::rand_token());
        let named = message_id.clone();
        let written = ctx.db.write(move |conn| {
            let drafts = repo::folders::by_jmap_role(conn, 1, roles::DRAFTS)?.unwrap();
            conn.execute(
                "INSERT INTO threads (account_id, subject_norm, last_message_at)
                 VALUES (1, 'plans', 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                                       from_addr, to_json, bcc_json, date, is_read, is_draft,
                                       body_state)
                 VALUES (?5, 1, ?1, ?2, 'Pläne für morgen', ?3,
                         '[{\"name\":\"Alice\",\"email\":\"alice@example.test\"}]',
                         '[{\"name\":null,\"email\":\"boss@example.test\"}]', ?4, 1, 1, 'cached')",
                params![drafts.id, named, from, now_ms(), conn.last_insert_rowid()],
            )?;
            let draft = conn.last_insert_rowid();
            let long = "Größe und Farbe müssen noch einmal besprochen werden. ".repeat(5);
            let text = format!("See you then.\n\n> {long}\n\n-- \nJo\n");
            let html = format!(
                "<div>See you <b>then</b>.</div><blockquote>{long}</blockquote>\
                 <div>-- <br>Jo &amp; Co&nbsp;<img src=\"data:image/png;base64,iVBORw0K\"></div>"
            );
            conn.execute(
                "INSERT INTO message_bodies (message_id, text_body, html_body) VALUES (?1, ?2, ?3)",
                params![draft, text, html],
            )?;
            Ok(draft)
        });
        let draft = written.await.unwrap();
        let mut cut = Self {
            _dir: dir,
            ctx,
            config,
            c,
            draft,
            message_id,
            email: String::new(),
            date: 0,
        };
        let save = draft_tests::save(&cut.ctx, draft).await;
        cut.run(save).await;
        let on_server = cut.on_server().await;
        assert_eq!(on_server.len(), 1, "{on_server:?}");
        (cut.email, cut.date) = on_server[0].clone();
        let lost = "UPDATE messages SET jmap_id = NULL, jmap_blob_id = NULL WHERE id = ?1";
        draft_tests::run_sql(&cut.ctx, lost, draft).await;
        let lost = "UPDATE threads SET jmap_id = NULL
                    WHERE id = (SELECT thread_id FROM messages WHERE id = ?1)";
        draft_tests::run_sql(&cut.ctx, lost, draft).await;
        cut
    }

    /// Run what waits, which gets the action `queued` done.
    async fn run(&self, queued: i64) {
        execute_actions(&self.ctx, &self.config, &self.c)
            .await
            .unwrap();
        let done = action(&self.ctx, queued).await;
        assert_eq!(done.0, "done", "{done:?}");
    }

    /// Sync, and download the texts as the standard setting does.
    async fn sync(&self) {
        run_sync(&self.ctx, &self.config, &self.c).await.unwrap();
        while download_once(&self.ctx, &self.config, &self.c).await {}
    }

    /// The Emails in Drafts with the draft's Message-ID, and their dates.
    async fn on_server(&self) -> Vec<(String, i64)> {
        let drafts = mailbox_with(&self.c, "drafts").await;
        let account = &self.c.account_id;
        let query = json!({"accountId": account, "filter": {"inMailbox": drafts}});
        let ids = on_mail(&self.c, "Email/query", query).await["ids"].clone();
        let get = json!({
            "accountId": account, "ids": ids, "properties": ["messageId", "receivedAt"]
        });
        let emails = on_mail(&self.c, "Email/get", get).await;
        let mut found = Vec::new();
        for email in emails["list"].as_array().unwrap() {
            if email["messageId"][0] == self.message_id.as_str() {
                let date = email["receivedAt"].as_str().unwrap();
                let date = chrono::DateTime::parse_from_rfc3339(date).unwrap();
                found.push((email["id"].as_str().unwrap().to_owned(), date.timestamp()));
            }
        }
        found.sort();
        found
    }

    /// The Emails of the messages here with the draft's Message-ID, and
    /// whether each has its original here.
    async fn here(&self) -> Vec<(Option<String>, bool)> {
        let message_id = self.message_id.clone();
        let here = self.ctx.db.read(move |conn| {
            let mut here = conn.prepare(
                "SELECT jmap_id, raw_path IS NOT NULL FROM messages
                 WHERE message_id = ?1 ORDER BY id",
            )?;
            let here = here.query_map([message_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(here.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        here.await.unwrap()
    }

    /// Another device saves the draft with a text of its own, a minute after
    /// this one: the date tells whose it is, to the second.
    async fn write_elsewhere(&self) -> String {
        let drafts = mailbox_with(&self.c, "drafts").await;
        let date = chrono::DateTime::from_timestamp(self.date + 60, 0).unwrap();
        let mail = json!({
            "mailboxIds": {drafts: true}, "keywords": {"$draft": true, "$seen": true},
            "receivedAt": date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "from": [{"email": "alice@example.test"}], "messageId": [self.message_id],
            "subject": "Pläne für morgen",
            "bodyValues": {"text": {"value": "Written on the phone."}},
            "textBody": [{"partId": "text", "type": "text/plain"}]
        });
        created(&self.c, "Email/set", mail).await
    }

    /// Queue the save again, with the note that it left when it stopped.
    async fn save_again(&self) -> i64 {
        let (draft, date) = (self.draft, self.date);
        let payload = json!({"draftId": draft, "jmapImporting": [date]});
        let queued = self.ctx.db.write(move |conn| {
            repo::actions::enqueue(conn, 1, "save_draft", Some(draft), None, &payload, None)
        });
        queued.await.unwrap()
    }
}

/// A draft that a lost answer left twice becomes one when it's saved or sent,
/// also when only its text was downloaded. With the server's copy in Trash it
/// goes out as well.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_drafts_that_are_the_same_become_one() {
    for sends in [false, true] {
        let cut = CutOff::new().await;
        cut.sync().await;
        let both = [(None, false), (Some(cut.email.clone()), false)];
        assert_eq!(cut.here().await, both, "sends: {sends}");
        let queued = draft_tests::queue(&cut.ctx, sends, cut.draft).await;
        cut.run(queued).await;
        assert_eq!(cut.here().await.len(), 1, "sends: {sends}");
        let left = cut.on_server().await;
        assert_eq!(left.len(), usize::from(!sends), "{left:?}");
        assert!(!left.iter().any(|(id, _)| *id == cut.email), "{left:?}");
    }

    let cut = CutOff::new().await;
    mailbox_with(&cut.c, "trash").await;
    sync_mailboxes(&cut.ctx, cut.config.id, &cut.c)
        .await
        .unwrap();
    cut.sync().await;
    let trashed = filing_tests::act(&cut.ctx, &cut.email, ActionKind::Trash, (None, None)).await;
    cut.run(trashed).await;
    cut.sync().await;
    let queued = draft_tests::queue(&cut.ctx, true, cut.draft).await;
    cut.run(queued).await;
}

/// What another device wrote after an interrupted save stays, and what that
/// save left goes, whether the next try, a sync or the deletion comes first.
#[tokio::test]
#[ignore = "needs a disposable Stalwart or Cyrus account on loopback"]
async fn real_server_keeps_a_draft_written_elsewhere() {
    for synced in [false, true] {
        let cut = CutOff::new().await;
        let theirs = cut.write_elsewhere().await;
        let save = cut.save_again().await;
        if synced {
            cut.sync().await;
            assert_eq!(cut.here().await.len(), 2);
        }
        cut.run(save).await;
        let ids = |emails: Vec<(String, i64)>| emails.into_iter().map(|(id, _)| id);
        let left = ids(cut.on_server().await).collect::<Vec<_>>();
        assert_eq!(left.len(), 2, "synced: {synced}, {left:?}");
        assert!(left.contains(&theirs), "synced: {synced}, {left:?}");
        assert!(!left.contains(&cut.email), "synced: {synced}, {left:?}");
        cut.sync().await;
        let here = cut.here().await.into_iter().filter_map(|(id, _)| id);
        let mut here = here.collect::<Vec<_>>();
        here.sort();
        assert_eq!(here, left, "synced: {synced}");
    }

    let cut = CutOff::new().await;
    let theirs = cut.write_elsewhere().await;
    cut.save_again().await;
    draft_tests::delete_here(&cut.ctx, cut.draft).await;
    cut.sync().await;
    assert_eq!(cut.here().await, [(Some(theirs.clone()), false)]);
    execute_actions(&cut.ctx, &cut.config, &cut.c)
        .await
        .unwrap();
    let left = cut.on_server().await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].0, theirs);
}
