//! Exercise the real mailbox worker, SQLite and durable queue over HTTP.
use super::*;
use crate::accounts::providers::GRAPH;
use crate::graph::test_server::{MockGraph, Response};
use serde_json::{Value, json};

const FOLDERS: &str = "https://graph.microsoft.com/v1.0/me/mailFolders/delta?$deltatoken=folders";
const NEXT: &str =
    "https://graph.microsoft.com/v1.0/me/mailfolders('inbox')/messages/delta?$skiptoken=A%2BB%3D";
const INBOX: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages/delta?$deltatoken=mail";
const ARCHIVE: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders/archive/messages/delta?$deltatoken=archive";

async fn graph_fixture(replies: Vec<Response>) -> Fixture<MockGraph> {
    let (dir, ctx) = context();
    let config = ctx
        .db
        .write(|conn| {
            let mut settings = AccountSettings::new(GRAPH.connection());
            settings.mail_history = MailHistory::OneMonth;
            let account_id = repo::accounts::insert(
                conn,
                &repo::accounts::NewAccount {
                    email: "ana@example.com",
                    display_name: Some("Ana"),
                    avatar_url: None,
                    provider: Provider::Microsoft,
                    auth_kind: AuthKind::Oauth2,
                    mail_protocol: GRAPH.mail_protocol,
                    username: "ana@example.com",
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: "",
                    incoming_host: GRAPH.incoming_host,
                    incoming_port: GRAPH.incoming_port,
                    smtp_host: GRAPH.smtp_host,
                    smtp_port: GRAPH.smtp_port,
                },
                &settings,
            )?;
            Ok(repo::accounts::get_config(conn, account_id)?.unwrap())
        })
        .await
        .unwrap();
    assert!(config.sends_mail());
    assert!(config.opens_shared_mailboxes());
    let names = WELL_KNOWN
        .into_iter()
        .chain(["archive", SYNC_ISSUES])
        .map(|name| Response::json(json!({"id":name})));
    let server = MockGraph::start(names.chain(replies).collect()).await;
    server.sign_in(&ctx.tokens, config.id).await;
    let session = Session {
        client: crate::sync::exchange::Mailbox::open(&ctx, &config)
            .await
            .unwrap(),
        folders: None,
    };
    let events = ctx.bus.subscribe();
    Fixture {
        _dir: dir,
        _server: server,
        ctx,
        config,
        session,
        live_since: ingest::live_since(now_ms()),
        counted: HashSet::new(),
        events,
    }
}

fn delta(link: &str, values: Vec<Value>) -> Response {
    Response::json(json!({"@odata.deltaLink": link, "value":values}))
}

fn folder(id: &str, name: &str) -> Value {
    json!({"id": id, "parentFolderId":"msgfolderroot","displayName":name,"isHidden":false})
}

fn message(folder: &str) -> Value {
    json!({
        "id":"stable","parentFolderId":folder,"subject":"Plan","isRead":false,
        "isDraft":false,"hasAttachments":false,"receivedDateTime":chrono::Utc::now().to_rfc3339(),
        "internetMessageId":"<plan@example.com>", "flag":{"flagStatus":"flagged"},
        "from":{"emailAddress":{"name":"Jo","address":"jo@example.com"}},
        "toRecipients":[{"emailAddress":{"address":"ana@example.com"}}]
    })
}

fn count(n: i64) -> Response {
    Response::json(json!({"unreadItemCount":n}))
}

#[tokio::test]
async fn localized_inbox_resumes_a_page_and_a_move_preserves_cached_mime() {
    let mut old = message("inbox");
    old["id"] = json!("old");
    old["receivedDateTime"] = json!("2019-01-01T00:00:00Z");
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nMessage-ID: <plan@example.com>\r\nSubject: Plan\r\n\r\nHello\r\n";
    let removed = || json!({"id":"stable","@removed":{"reason":"deleted"}});
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Entrada"), folder("archive", "Archivo")],
        ),
        Response::json(json!({"@odata.nextLink":NEXT,"value":[message("inbox")]})),
        delta(INBOX, vec![old]),
        delta(ARCHIVE, vec![]),
        count(2),
        count(0),
        Response::json(json!(raw)),
        // The source is checked first. Graph calls both a move and a deletion "deleted".
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![removed()]),
        Response::json(message("archive")),
        delta(ARCHIVE, vec![message("archive")]),
        count(1),
        count(1),
        // Replaying the source removal must not evict the destination.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![removed()]),
        delta(ARCHIVE, vec![]),
        count(1),
        // The message is actually gone.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(ARCHIVE, vec![removed()]),
        Response {
            status: 404,
            body: json!({"error":{"code":"ErrorItemNotFound"}}),
        },
        count(0),
    ])
    .await;
    assert!(f.pass().await.inbox_current);
    assert_eq!(f.messages().await, [kept("Entrada", "Plan", false, true)]);
    assert_eq!(f.unread_on_server("Entrada").await, (Some(2), Some(1)));
    assert!(f.announced().is_empty());
    let id = f.message_id("stable").await.unwrap();
    fetch_body(&f.ctx, &f.config, &f.session.client, id, BodyFetch::Open)
        .await
        .unwrap();
    let body = f.body("stable").await;
    assert_eq!(
        std::fs::read_to_string(body.1.as_ref().unwrap()).unwrap(),
        raw
    );
    for _ in 0..2 {
        assert!(f.pass().await.inbox_current);
        assert_eq!(f.messages().await, [kept("Archivo", "Plan", false, true)]);
        assert_eq!(f.message_id("stable").await, Some(id));
        assert_eq!(f.body("stable").await, body);
    }
    f.pass().await;
    assert!(f.messages().await.is_empty());
    let requests = f._server.finish().await;
    assert_eq!(
        requests[10].path,
        NEXT.strip_prefix("https://graph.microsoft.com").unwrap()
    );
    assert!(!requests[9].path.contains("filter"));
    assert_eq!(requests[14].path, "/v1.0/me/messages/stable/$value");
    assert_eq!(
        requests[16].path,
        INBOX.strip_prefix("https://graph.microsoft.com").unwrap()
    );
    assert!(
        requests
            .iter()
            .all(|r| r.headers.contains("IdType=\"ImmutableId\""))
    );
}

#[tokio::test]
async fn expired_mail_and_folder_cursors_relist_without_losing_queued_changes() {
    let tree = || delta(FOLDERS, vec![folder("inbox", "Inbox")]);
    let gone = || Response {
        status: 410,
        body: json!({}),
    };
    let mut f = graph_fixture(vec![
        tree(),
        delta(INBOX, vec![message("inbox")]),
        count(1),
        gone(),
        tree(),
        gone(),
        delta(INBOX, vec![message("inbox")]),
        count(1),
        Response::json(json!({})),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::MarkRead, None).await;
    assert!(f.pass().await.inbox_current);
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", true, true)]);
    assert_eq!(f.message_id("stable").await, Some(id));
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    let requests = f._server.finish().await;
    let patch = requests.last().unwrap();
    assert_eq!(patch.method, "PATCH");
    assert_eq!(patch.path, "/v1.0/me/messages/stable");
    assert_eq!(patch.body["isRead"], true);
}

#[tokio::test]
async fn graph_prefetch_respects_attachment_policy_and_records_mime_size() {
    let mut with_file = message("inbox");
    with_file["hasAttachments"] = json!(true);
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nSubject: Plan\r\n\r\nHello";
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, vec![with_file]),
        count(1),
        Response::json(json!(raw)),
    ])
    .await;
    f.pass().await;
    f.config.settings.download = DownloadPolicy::Messages;
    assert!(
        !download_ahead(&f.ctx, &f.config, &f.session.client)
            .await
            .unwrap()
    );
    assert_eq!(f.body("stable").await.0, "none");
    f.config.settings.download = DownloadPolicy::Everything;
    assert!(
        download_ahead(&f.ctx, &f.config, &f.session.client)
            .await
            .unwrap()
    );
    assert_eq!(f.body("stable").await.0, "cached");
    let account_id = f.config.id;
    let kept = f
        .ctx
        .db
        .read(move |conn| repo::ews::message(conn, account_id, "stable"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.size, Some(raw.len() as i64));
    let requests = f._server.finish().await;
    assert_eq!(
        requests.last().unwrap().path,
        "/v1.0/me/messages/stable/$value"
    );
}

#[tokio::test]
async fn a_graph_send_is_never_replayed_after_a_lost_reply_or_a_filing_failure() {
    for (status, fail_filing) in [(202, false), (503, false), (202, true)] {
        let sent =
            "https://graph.microsoft.com/v1.0/me/mailFolders/sentitems/messages/delta?opaque";
        let mut f = graph_fixture(vec![
            delta(
                FOLDERS,
                vec![folder("inbox", "Inbox"), folder("sentitems", "Sent Items")],
            ),
            delta(INBOX, vec![]),
            delta(sent, vec![]),
            count(0),
            count(0),
            Response {
                status,
                body: json!({}),
            },
        ])
        .await;
        f.pass().await;
        let account_id = f.config.id;
        let sent_folder = f.folder_id("Sent Items").await;
        let action_id = f
            .ctx
            .db
            .write(move |conn| {
                conn.execute("INSERT INTO threads (account_id) VALUES (?1)", [account_id])?;
                let thread = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO messages
                 (account_id, thread_id, from_addr, to_json, subject, date, is_draft, body_state)
                 VALUES (?1, ?2, 'ana@example.com', ?3, 'Meeting', ?4, 1, 'cached')",
                    params![
                        account_id,
                        thread,
                        json!([{"name":"Jo","email":"jo@example.com"}]).to_string(),
                        now_ms()
                    ],
                )?;
                let draft = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO message_bodies (message_id, text_body) VALUES (?1, 'Hi Jo')",
                    [draft],
                )?;
                if fail_filing {
                    conn.execute_batch(
                        "CREATE TRIGGER refuse_filing BEFORE UPDATE OF is_draft ON messages
                    WHEN NEW.is_draft = 0 BEGIN SELECT RAISE(ABORT, 'filing failed'); END;",
                    )?;
                }
                repo::actions::enqueue(
                    conn,
                    account_id,
                    "send",
                    Some(draft),
                    Some(thread),
                    &json!({"draftId":draft}),
                    None,
                )
            })
            .await
            .unwrap();
        let process = || crate::queue::execute_due_sends(&f.ctx, &f.config);
        assert_eq!(process().await.unwrap().processed, 1);
        assert_eq!(process().await.unwrap().processed, 0);
        let (state, uncertain, folder_id) = f.ctx.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT a.state, COALESCE(json_extract(a.payload, '$.uncertain'), 0), m.folder_id
                 FROM pending_actions a JOIN messages m ON m.id = a.message_id WHERE a.id = ?1",
                [action_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, Option<i64>>(2)?)),
            )?)
        }).await.unwrap();
        if status == 202 && !fail_filing {
            assert_eq!(state, "done");
            assert!(!uncertain);
            assert_eq!(folder_id, Some(sent_folder));
        } else {
            assert_eq!(state, "failed");
            assert!(uncertain);
        }
        let requests = f._server.finish().await;
        assert_eq!(requests.last().unwrap().path, "/v1.0/me/sendMail");
    }
}

#[tokio::test]
async fn a_delayed_drafts_page_cannot_move_a_sent_message_back_to_drafts() {
    let drafts = "https://graph.microsoft.com/v1.0/me/mailFolders/drafts/messages/delta?drafts";
    let sent = "https://graph.microsoft.com/v1.0/me/mailFolders/sentitems/messages/delta?sent";
    let mut delivered = message("sentitems");
    delivered["isRead"] = json!(true);
    let mut stale = message("drafts");
    stale["isDraft"] = json!(true);
    stale["changeKey"] = json!("before-send");
    stale["subject"] = json!("Earlier subject");
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![
                folder("inbox", "Inbox"),
                folder("drafts", "Drafts"),
                folder("sentitems", "Sent"),
            ],
        ),
        delta(INBOX, vec![]),
        delta(drafts, vec![]),
        delta(sent, vec![delivered]),
        count(0),
        count(0),
        count(0),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(drafts, vec![stale]),
        delta(sent, vec![]),
        count(0),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    let before = f.messages().await;
    assert_eq!(before, [kept("Sent", "Plan", true, true)]);
    f.pass().await;
    assert_eq!(f.messages().await, before);
    assert_eq!(f.message_id("stable").await, Some(id));
    f._server.finish().await;
}

#[tokio::test]
async fn outlook_edits_refresh_a_draft_but_leave_local_changes_in_a_separate_copy() {
    let drafts = "https://graph.microsoft.com/v1.0/me/mailFolders/drafts/messages/delta?drafts";
    let revision = |key: &str| {
        let mut draft = message("drafts");
        draft["isDraft"] = json!(true);
        draft["isRead"] = json!(true);
        draft["changeKey"] = json!(key);
        delta(drafts, vec![draft])
    };
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("drafts", "Drafts")],
        ),
        delta(INBOX, vec![]),
        revision("one"),
        count(0),
        count(0),
        Response::json(json!("Subject: Plan\r\n\r\nVersion one")),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        revision("two"),
        count(0),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        revision("three"),
        count(0),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    fetch_body(&f.ctx, &f.config, &f.session.client, id, BodyFetch::Open)
        .await
        .unwrap();
    assert_eq!(f.body("stable").await.0, "cached");
    f.pass().await;
    assert_eq!(f.body("stable").await.0, "none");
    let edited = f.message_id("stable").await.unwrap();
    f.ctx
        .db
        .write(move |conn| {
            conn.execute("INSERT INTO drafts_meta (message_id) VALUES (?1)", [edited])?;
            conn.execute(
                "UPDATE messages SET subject = 'Local' WHERE id = ?1",
                [edited],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    f.pass().await;
    assert_ne!(f.message_id("stable").await, Some(edited));
    let local = f
        .ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT subject FROM messages WHERE id = ?1 AND is_draft = 1 AND ews_id IS NULL",
                [edited],
                |row| row.get::<_, String>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(local, "Local");
    let requests = f._server.finish().await;
    assert!(requests[10].path.contains("changeKey"));
}
