//! Exercise the real mailbox worker, SQLite and durable queue over HTTP.
use super::*;
use crate::accounts::providers::GRAPH;
use crate::graph::test_server::{MockGraph, Pace, Response, grant};
use serde_json::{Value, json};

#[path = "graph_listing_tests.rs"]
mod graph_listing_tests;

#[path = "graph_search_tests.rs"]
mod search_tests;

const FOLDERS: &str = "https://graph.microsoft.com/v1.0/me/mailFolders/delta?$deltatoken=folders";
const NEXT: &str =
    "https://graph.microsoft.com/v1.0/me/mailfolders('inbox')/messages/delta?$skiptoken=A%2BB%3D";
const INBOX: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages/delta?$deltatoken=mail";
const ARCHIVE: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders/archive/messages/delta?$deltatoken=archive";
const TRASH: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders/deleteditems/messages/delta?$deltatoken=trash";

async fn graph_fixture(replies: Vec<Response>) -> Fixture<MockGraph> {
    let replies = replies.into_iter().map(|reply| (reply, Pace::AtOnce));
    paced_fixture(replies.collect()).await
}

async fn paced_fixture(replies: Vec<(Response, Pace)>) -> Fixture<MockGraph> {
    let (dir, ctx) = context();
    graph_fixture_in(dir, ctx, replies).await
}

async fn graph_fixture_in(
    dir: tempfile::TempDir,
    ctx: SyncCtx,
    replies: Vec<(Response, Pace)>,
) -> Fixture<MockGraph> {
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
        .map(|name| (Response::json(json!({"id":name})), Pace::AtOnce));
    let server = MockGraph::start_paced(names.chain(replies).collect()).await;
    server.sign_in(&ctx.tokens, config.id).await;
    let session = Session {
        client: crate::sync::exchange::Mailbox::open(&ctx, &config)
            .await
            .unwrap(),
        folders: None,
        rounds: HashMap::new(),
        waited: None,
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
async fn a_queued_graph_delete_spares_mail_restored_before_or_during_replay() {
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nSubject: Plan\r\n\r\nKeep this";
    for race in [false, true] {
        let mut replies = vec![
            delta(
                FOLDERS,
                vec![folder("inbox", "Inbox"), folder("deleteditems", "Trash")],
            ),
            delta(INBOX, vec![]),
            delta(TRASH, vec![message("deleteditems")]),
            count(0),
            count(1),
            Response::json(json!(raw)),
        ];
        if race {
            // Outlook restores the message between the parent check and the write.
            replies.push(Response::json(message("deleteditems")));
            replies.push(Response {
                status: 404,
                body: json!({"error":{"code":"ErrorItemNotFound"}}),
            });
        }
        replies.extend([
            Response::json(message("inbox")),
            delta(FOLDERS, vec![]),
            delta(INBOX, vec![message("inbox")]),
            delta(
                TRASH,
                vec![json!({"id":"stable","@removed":{"reason":"deleted"}})],
            ),
            count(1),
            count(0),
        ]);
        let mut f = graph_fixture(replies).await;
        f.pass().await;
        let id = f.message_id("stable").await.unwrap();
        fetch_body(&f.ctx, &f.config, &f.session.client, id, BodyFetch::Open)
            .await
            .unwrap();
        let cached = f.body("stable").await;
        f.act(id, ActionKind::DeletePermanently, None).await;
        // The worker replays the offline queue before reading the next deltas.
        f.actions().await;
        assert!(f.unfinished().await.is_empty());
        assert_eq!(f.messages().await, [kept("Inbox", "Plan", false, true)]);
        f.pass().await;
        assert_eq!(f.message_id("stable").await, Some(id));
        assert_eq!(f.body("stable").await, cached);
        assert_eq!(std::fs::read_to_string(cached.1.unwrap()).unwrap(), raw);
        let requests = f._server.finish().await;
        let writes: Vec<_> = requests.iter().filter(|r| r.method != "GET").collect();
        assert_eq!(writes.len(), usize::from(race));
        if race {
            assert_eq!(writes[0].method, "POST");
            assert_eq!(
                writes[0].path,
                "/v1.0/me/mailFolders/deleteditems/messages/stable/permanentDelete"
            );
        }
    }
}

#[tokio::test]
async fn a_queued_graph_delete_removes_a_message_still_in_junk() {
    let junk = "https://graph.microsoft.com/v1.0/me/mailFolders/junkemail/messages/delta?junk";
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("junkemail", "Spam")],
        ),
        delta(INBOX, vec![]),
        delta(junk, vec![message("junkemail")]),
        count(0),
        count(1),
        Response::json(message("junkemail")),
        Response {
            status: 204,
            body: Value::Null,
        },
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::DeletePermanently, None).await;
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert!(f.messages().await.is_empty());
    let requests = f._server.finish().await;
    let delete = requests.last().unwrap();
    assert_eq!(delete.method, "POST");
    assert_eq!(
        delete.path,
        "/v1.0/me/mailFolders/junkemail/messages/stable/permanentDelete"
    );
}

#[tokio::test]
async fn graph_deletions_require_the_queued_source_even_after_a_transfer() {
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("archive", "Archive")],
        ),
        delta(INBOX, vec![message("inbox")]),
        delta(ARCHIVE, vec![]),
        count(1),
        count(0),
        Response::json(message("archive")),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    let account = f.config.id;
    let inbox = f.folder_id("Inbox").await;
    let archive = f.folder_id("Archive").await;
    f.ctx
        .db
        .write(move |conn| {
            for (kind, payload) in [
                ("remove_transferred", json!({})),
                ("remove_transferred", json!({"folderId":archive})),
                ("delete_permanently", json!({"folderId":inbox})),
                ("remove_transferred", json!({"folderId":inbox})),
            ] {
                repo::actions::enqueue(conn, account, kind, Some(id), None, &payload, None)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    f.actions().await;
    let rejected = f.unfinished().await;
    assert_eq!(rejected.len(), 3);
    assert!(rejected.iter().all(|(_, state, _)| state == "failed"));
    assert_eq!(f.message_id("stable").await, Some(id));
    assert_eq!(f.messages().await, [kept("Archive", "Plan", false, true)]);
    let requests = f._server.finish().await;
    assert!(requests.iter().all(|r| r.method == "GET"));
    assert_eq!(
        requests
            .iter()
            .filter(
                |r| r.path.contains("parentFolderId") && r.path.starts_with("/v1.0/me/messages/")
            )
            .count(),
        1
    );
}

/// `count` messages in `folder`, from `m0` on.
fn messages(folder: &str, count: usize) -> Vec<Value> {
    let messages = (0..count).map(|at| {
        let mut one = message(folder);
        one["id"] = json!(format!("m{at}"));
        one["subject"] = json!(format!("Plan {at}"));
        one["internetMessageId"] = json!(format!("<m{at}@example.com>"));
        one
    });
    messages.collect()
}

/// The answer to a batch, with what became of each of its requests.
fn answers(of: Vec<Value>) -> Response {
    let answers = of.into_iter().enumerate().map(|(id, mut answer)| {
        answer["id"] = json!(id.to_string());
        answer
    });
    Response::json(json!({"responses": answers.collect::<Vec<_>>()}))
}

/// The URLs of what a batch asks for.
fn asked(request: &crate::graph::test_server::Request) -> Vec<&str> {
    let asked = request.body["requests"].as_array().unwrap().iter();
    asked.map(|it| it["url"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn graph_moves_go_out_in_batches_and_keep_the_ids() {
    let moved = |count| answers(vec![json!({"status":201,"body":{}}); count]);
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("archive", "Archive")],
        ),
        delta(INBOX, messages("inbox", 22)),
        delta(ARCHIVE, vec![]),
        count(22),
        count(0),
        moved(20),
        moved(2),
    ])
    .await;
    f.pass().await;
    let mut ids = Vec::new();
    for at in 0..22 {
        let id = f.message_id(&format!("m{at}")).await.unwrap();
        f.act(id, ActionKind::Archive, None).await;
        ids.push(id);
    }
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert!(f.messages().await.iter().all(|it| it.0 == "Archive"));
    for (at, id) in ids.into_iter().enumerate() {
        assert_eq!(f.message_id(&format!("m{at}")).await, Some(id));
    }
    let requests = f._server.finish().await;
    let [first, second] = &requests[requests.len() - 2..] else {
        panic!("no requests");
    };
    assert_eq!(first.path, "/v1.0/$batch");
    assert_eq!(asked(first).len(), 20);
    assert_eq!(asked(first)[0], "/me/messages/m0/move");
    assert_eq!(
        asked(second),
        ["/me/messages/m20/move", "/me/messages/m21/move"]
    );
}

#[tokio::test]
async fn graph_deletes_many_only_where_the_user_did() {
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("deleteditems", "Trash")],
        ),
        delta(INBOX, vec![]),
        delta(TRASH, messages("deleteditems", 3)),
        count(0),
        count(3),
        answers(vec![
            json!({"status":200,"body":{"id":"m0","parentFolderId":"deleteditems"}}),
            // Restored on another device.
            json!({"status":200,"body":{"id":"m1","parentFolderId":"inbox"}}),
            json!({"status":404,"body":{"error":{"code":"ErrorItemNotFound"}}}),
        ]),
        Response {
            status: 204,
            body: Value::Null,
        },
    ])
    .await;
    f.pass().await;
    for at in 0..3 {
        let id = f.message_id(&format!("m{at}")).await.unwrap();
        f.act(id, ActionKind::DeletePermanently, None).await;
    }
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert_eq!(f.messages().await, [kept("Inbox", "Plan 1", false, true)]);
    let requests = f._server.finish().await;
    let deletions = requests.iter().filter(|it| it.path.contains("Delete"));
    assert_eq!(
        deletions.map(|it| it.path.as_str()).collect::<Vec<_>>(),
        ["/v1.0/me/mailFolders/deleteditems/messages/m0/permanentDelete"]
    );
}

#[tokio::test]
async fn a_limit_inside_a_graph_batch_holds_up_only_what_met_it() {
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, messages("inbox", 3)),
        count(3),
        answers(vec![
            json!({"status":200,"body":{}}),
            json!({"status":429,"headers":{"Retry-After":"21"}}),
            json!({"status":404,"body":{"error":{"code":"ErrorItemNotFound"}}}),
        ]),
    ])
    .await;
    f.pass().await;
    for at in 0..3 {
        let id = f.message_id(&format!("m{at}")).await.unwrap();
        f.act(id, ActionKind::MarkRead, None).await;
    }
    let ran = run_actions(&f.ctx, &f.config, &f.session.client, &mut false).await;
    assert!(matches!(
        ran,
        Err(crate::error::CoreError::RateLimited { .. })
    ));
    assert_eq!(f.messages().await.len(), 2);
    let waiting = f.waiting().await;
    let [(attempts, due)] = waiting.as_slice() else {
        panic!("{waiting:?}");
    };
    assert_eq!(*attempts, 0);
    assert!((15_000..=21_000).contains(&(due - now_ms())));
    f._server.finish().await;
}

#[tokio::test]
async fn a_graph_deletion_waits_for_the_move_before_it() {
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("deleteditems", "Trash")],
        ),
        delta(INBOX, vec![message("inbox")]),
        delta(TRASH, vec![]),
        count(1),
        count(0),
        Response {
            status: 500,
            body: Value::Null,
        },
        // Where it is, as the move may have gone through.
        Response::json(message("inbox")),
        Response {
            status: 201,
            body: json!({"id":"stable"}),
        },
        Response::json(message("deleteditems")),
        Response {
            status: 204,
            body: Value::Null,
        },
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::Trash, None).await;
    f.act(id, ActionKind::DeletePermanently, None).await;
    // The first turn ends with the move that failed.
    f.actions().await;
    f.actions().await;
    // Until then, the server has the message in the Inbox.
    let waiting = f.waiting().await;
    assert_eq!(waiting.len(), 2);
    assert_eq!(waiting[0].1, waiting[1].1);
    f.try_again().await;
    assert!(f.unfinished().await.is_empty());
    assert!(f.messages().await.is_empty());
    let requests = f._server.finish().await;
    let last = requests.last().unwrap();
    assert_eq!(
        last.path,
        "/v1.0/me/mailFolders/deleteditems/messages/stable/permanentDelete"
    );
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

/// A message a rule waits for comes for as long as its data does, so the
/// next pass doesn't start over with it (#1701). One that comes ahead of
/// time ends in time, as the account's sync waits for it.
#[tokio::test]
async fn issue_1701_a_rule_gets_a_large_graph_message_on_a_slow_line() {
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nSubject: Plan\r\n\r\nYour invoice";
    // Two seconds in all, of a server that may be silent for one.
    let slow = || Pace::Pieces(10, Duration::from_millis(200));
    let mut second = message("inbox");
    second["id"] = json!("second");
    second["subject"] = json!("Lunch");
    second["internetMessageId"] = json!("<lunch@example.com>");
    let at_once = |reply| (reply, Pace::AtOnce);
    let mut f = paced_fixture(vec![
        at_once(delta(FOLDERS, vec![folder("inbox", "Inbox")])),
        at_once(delta(INBOX, vec![second])),
        at_once(count(1)),
        at_once(delta(FOLDERS, vec![])),
        at_once(delta(INBOX, vec![message("inbox")])),
        (Response::json(json!(raw)), slow()),
        at_once(count(2)),
        (Response::json(json!(raw)), slow()),
    ])
    .await;
    let crate::sync::exchange::Mailbox::Graph(mail) = &mut f.session.client else {
        panic!("the account isn't on Graph");
    };
    mail.set_wait(Duration::from_secs(1));
    f.pass().await;
    let account_id = f.config.id;
    f.ctx
        .db
        .write(move |conn| {
            let rule = crate::models::MailRule {
                id: 0,
                account_id: Some(account_id),
                name: "Invoices".into(),
                enabled: true,
                match_all: true,
                conditions: vec![crate::models::RuleCondition {
                    field: crate::models::RuleField::Body,
                    header: String::new(),
                    op: crate::models::RuleOp::Contains,
                    value: "invoice".into(),
                    negate: false,
                }],
                actions: vec![crate::models::RuleAction::MarkRead],
                stop: false,
            };
            repo::rules::save(conn, &rule, now_ms()).map(drop)
        })
        .await
        .unwrap();
    f.pass().await;
    assert_eq!(f.body("stable").await.0, "cached");
    assert_eq!(
        f.messages().await,
        [
            kept("Inbox", "Lunch", false, true),
            kept("Inbox", "Plan", true, true)
        ]
    );

    f.config.settings.download = DownloadPolicy::Messages;
    let ahead = download_ahead(&f.ctx, &f.config, &f.session.client).await;
    assert!(matches!(ahead, Err(CoreError::Offline)), "{ahead:?}");
    assert_eq!(f.body("second").await.0, "none");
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

/// A Graph id stays the same when a message moves, so the server is asked for
/// its folder before the move is taken back, and nothing moves that is there.
#[tokio::test]
async fn undo_after_a_lost_graph_answer_asks_where_the_message_is() {
    for (now_in, moves) in [("archive", 2), ("inbox", 1)] {
        let mut replies = vec![
            delta(
                FOLDERS,
                vec![folder("inbox", "Inbox"), folder("archive", "Archive")],
            ),
            delta(INBOX, vec![message("inbox")]),
            delta(ARCHIVE, vec![]),
            count(1),
            count(0),
            Response {
                status: 502,
                body: json!({}),
            },
            Response::json(json!({"id": "stable", "parentFolderId": now_in})),
        ];
        if moves == 2 {
            replies.push(Response {
                status: 201,
                body: json!({"id": "stable"}),
            });
        }
        let mut f = graph_fixture(replies).await;
        f.pass().await;
        let id = f.message_id("stable").await.unwrap();
        f.act(id, ActionKind::Archive, None).await;
        f.actions().await;
        assert!(f.undo().await);
        f.try_again().await;
        assert_eq!(f.messages().await, [kept("Inbox", "Plan", false, true)]);
        let requests = f._server.finish().await;
        let moved = requests.iter().filter(|it| it.path.ends_with("/move"));
        let moved = moved.map(|it| it.body["destinationId"].clone());
        assert_eq!(moved.collect::<Vec<_>>(), ["archive", "inbox"][..moves]);
    }
}

/// The first sync of an Inbox with one message, and then these `replies`.
fn from_the_start(replies: Vec<Response>) -> Vec<Response> {
    let folders = vec![folder("inbox", "Inbox"), folder("archive", "Archive")];
    let mut all = vec![
        delta(FOLDERS, folders),
        delta(INBOX, vec![message("inbox")]),
        delta(ARCHIVE, vec![]),
        count(1),
        count(0),
    ];
    all.extend(replies);
    all
}

fn moved_message() -> Response {
    Response {
        status: 201,
        body: json!({"id": "stable"}),
    }
}

/// The message is in the Inbox with nothing left to do. After the first `tries`,
/// Graph was told to archive it, and then to move it back.
async fn is_back(f: &mut Fixture<MockGraph>, tries: usize) {
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", false, true)]);
    assert!(f.unfinished().await.is_empty());
    let requests = f._server.finish().await;
    let moved = requests.iter().filter(|it| it.path.ends_with("/move"));
    let moved = moved.map(|it| it.body["destinationId"].clone());
    let moved = moved.collect::<Vec<_>>();
    assert_eq!(moved[tries..], ["archive", "inbox"]);
}

/// Undo comes while Graph is asked where the message is, which it never moved.
/// So the move goes out first, and Undo after it.
#[tokio::test]
async fn undo_while_graph_is_asked_goes_out_last() {
    let mut f = graph_fixture(from_the_start(vec![
        Response {
            status: 502,
            body: json!({}),
        },
        Response::json(message("inbox")),
        moved_message(),
        Response::json(message("archive")),
        moved_message(),
    ]))
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::Archive, None).await;
    f.actions().await;
    let due = f.ctx.db.write(|conn| {
        let sql = "UPDATE pending_actions SET not_before = NULL WHERE state = 'pending'";
        Ok(conn.execute(sql, [])?)
    });
    due.await.unwrap();
    f.undo_meanwhile(&f.session.client).await.unwrap();
    f.try_again().await;
    // The first try, whose answer was a gateway's error.
    is_back(&mut f, 1).await;
}

/// Undo comes during the first try, which never reaches Graph, as the sign-in
/// ran out. So the move still goes out before it.
#[tokio::test]
async fn undo_during_a_try_without_a_sign_in_goes_out_last() {
    let mut f = graph_fixture(from_the_start(vec![
        moved_message(),
        Response::json(message("archive")),
        moved_message(),
    ]))
    .await;
    let token = f._server.token.clone();
    let sign_in = "undo-without-a-sign-in";
    let client = "11111111-2222-4333-8444-555555555555".into();
    let (tokens, account_id) = (&f.ctx.tokens, f.config.id);
    let stored = tokens.store_initial(
        account_id,
        token.clone(),
        Some(3600),
        Some(sign_in.into()),
        client,
        None,
    );
    stored.await.unwrap();
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::Archive, None).await;
    grant(sign_in, "", None);
    f.ctx.tokens.invalidate_rejected(account_id, &token).await;
    let error = f.undo_meanwhile(&f.session.client).await.unwrap_err();
    assert!(matches!(error, CoreError::NeedsReauth), "{error:?}");
    grant(sign_in, "", Some(&token));
    f.try_again().await;
    is_back(&mut f, 0).await;
}

/// A draft in Trash with version "one" that moves to Drafts here, and what
/// Graph answers from the move on: `before` is the version it has just before.
async fn graph_draft_moves(before: &str, then: Vec<Response>) -> (Fixture<MockGraph>, i64) {
    let mut first = vec![
        delta(
            FOLDERS,
            vec![
                folder("inbox", "Inbox"),
                folder("drafts", "Drafts"),
                folder("deleteditems", "Deleted Items"),
            ],
        ),
        delta(INBOX, vec![]),
        delta(TRASH, vec![graph_draft("deleteditems", "one", "Plan")]),
        delta(DRAFTS, vec![]),
        count(0),
        count(0),
        count(0),
        Response::json(graph_draft("deleteditems", before, "Plan")),
        Response {
            status: 201,
            body: graph_draft("drafts", "two", "Plan"),
        },
    ];
    first.extend(then);
    let mut f = graph_fixture(first).await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    assert_eq!(f.messages().await[0].0, "Deleted Items");
    let target = f.folder_id("Drafts").await;
    f.act(id, ActionKind::Move, Some(target)).await;
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert_eq!(f.messages().await, [kept("Drafts", "Plan", true, true)]);
    assert_eq!(f.message_id("stable").await, Some(id));
    (f, id)
}

const DRAFTS: &str = "https://graph.microsoft.com/v1.0/me/mailFolders/drafts/messages/delta?drafts";

fn graph_draft(folder: &str, version: &str, subject: &str) -> Value {
    let mut draft = message(folder);
    draft["isDraft"] = json!(true);
    draft["isRead"] = json!(true);
    draft["changeKey"] = json!(version);
    draft["subject"] = json!(subject);
    draft
}

/// A sync that finds the draft in Drafts, in this version.
fn found_in_drafts(version: &str, subject: &str) -> Vec<Response> {
    vec![
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(
            TRASH,
            vec![json!({"id":"stable","@removed":{"reason":"deleted"}})],
        ),
        delta(DRAFTS, vec![graph_draft("drafts", version, subject)]),
        count(0),
        count(0),
    ]
}

/// A draft goes from Trash back to Drafts as itself: Graph moves the message,
/// and nothing is created (#1370).
#[tokio::test]
async fn a_draft_leaves_trash_for_drafts_on_graph() {
    let mut then = found_in_drafts("two", "Plan");
    // Then Outlook edits it.
    then.extend([
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(TRASH, vec![]),
        delta(DRAFTS, vec![graph_draft("drafts", "three", "Plan B")]),
        count(0),
    ]);
    let (mut f, id) = graph_draft_moves("one", then).await;
    // Written on since, it is still one draft once a sync meets it there.
    f.write_draft(id, "Local").await;
    f.pass().await;
    assert_eq!(f.messages().await, [kept("Drafts", "Local", true, true)]);
    assert_eq!(f.message_id("stable").await, Some(id));
    f.pass().await;
    f.has_both_drafts(id, "Local", "Plan B").await;
    let requests = f._server.finish().await;
    let moves = requests
        .iter()
        .filter(|request| request.path.ends_with("/move"));
    assert_eq!(moves.count(), 1);
}

/// Outlook edits the draft right after the move, or while the move waits
/// here: its text shows beside what was written here.
#[tokio::test]
async fn an_edit_around_a_move_is_seen_on_graph() {
    for (before, after) in [("one", "three"), ("edited", "two")] {
        for written in [true, false] {
            let then = found_in_drafts(after, "Plan B");
            let (mut f, id) = graph_draft_moves(before, then).await;
            if written {
                f.write_draft(id, "Local").await;
            }
            f.pass().await;
            if written {
                f.has_both_drafts(id, "Local", "Plan B").await;
            } else {
                assert_eq!(f.messages().await, [kept("Drafts", "Plan B", true, true)]);
            }
            f._server.finish().await;
        }
    }
}

/// The server refuses to show one of two drafts that move at once. That one
/// stays where it was, and the other one moves.
#[tokio::test]
async fn a_draft_the_server_refuses_to_show_holds_up_no_other() {
    let mut other = graph_draft("deleteditems", "one", "Other");
    other["id"] = json!("other");
    other["internetMessageId"] = json!("<other@example.com>");
    let mut moved = other.clone();
    moved["parentFolderId"] = json!("drafts");
    moved["changeKey"] = json!("two");
    let folders = vec![
        folder("inbox", "Inbox"),
        folder("drafts", "Drafts"),
        folder("deleteditems", "Deleted Items"),
    ];
    let mut f = graph_fixture(vec![
        delta(FOLDERS, folders),
        delta(INBOX, vec![]),
        delta(
            TRASH,
            vec![graph_draft("deleteditems", "one", "Plan"), other.clone()],
        ),
        delta(DRAFTS, vec![]),
        count(0),
        count(0),
        count(0),
        Response {
            status: 403,
            body: json!({"error":{"code":"ErrorAccessDenied"}}),
        },
        Response::json(other),
        Response {
            status: 201,
            body: moved,
        },
    ])
    .await;
    f.pass().await;
    let target = f.folder_id("Drafts").await;
    for id in ["stable", "other"] {
        let id = f.message_id(id).await.unwrap();
        f.act(id, ActionKind::Move, Some(target)).await;
    }
    f.actions().await;
    let left = f.unfinished().await;
    assert_eq!(left.len(), 1, "{left:?}");
    assert_eq!(left[0].1, "failed");
    let messages = f.messages().await;
    assert_eq!(messages.len(), 2);
    assert!(messages.contains(&kept("Drafts", "Other", true, true)));
    assert!(messages.contains(&kept("Deleted Items", "Plan", true, true)));
    f._server.finish().await;
}

/// A draft goes out while its move to Drafts is under way, or the move comes
/// due while it goes out: it ends in Sent, and no draft is left in Drafts.
#[tokio::test]
async fn a_send_and_the_move_of_its_draft_take_turns_on_graph() {
    for move_first in [true, false] {
        let replies = if move_first {
            vec![
                Response::json(graph_draft("deleteditems", "one", "Plan")),
                Response {
                    status: 201,
                    body: graph_draft("drafts", "two", "Plan"),
                },
                status(202),
                Response::json(graph_draft("drafts", "two", "Plan")),
                status(204),
            ]
        } else {
            vec![
                status(202),
                Response::json(graph_draft("deleteditems", "one", "Plan")),
                status(204),
            ]
        };
        let (mut f, id) = graph_draft_in_trash(replies).await;
        let target = f.folder_id("Drafts").await;
        f.act(id, ActionKind::Move, Some(target)).await;
        f.send_beside_the_move(id, move_first).await;
        assert_eq!(
            f.messages().await,
            [kept("Sent Items", "Plan", true, true)],
            "{move_first}"
        );
        let expected: &[_] = if move_first {
            &[
                "messages/stable/move",
                "sendMail",
                "mailFolders/drafts/messages/stable",
            ]
        } else {
            &["sendMail", "mailFolders/deleteditems/messages/stable"]
        };
        assert_eq!(changes(&mut f).await, expected);
    }
}

/// What Graph was asked to change, in order.
async fn changes(f: &mut Fixture<MockGraph>) -> Vec<String> {
    let requests = f._server.finish().await;
    let asked = requests.iter().filter(|request| request.method != "GET");
    let asked = asked.map(|request| request.path.trim_start_matches("/v1.0/me/").to_owned());
    asked.collect()
}

/// A draft in Trash with the version "one" on Graph, and what that answers from
/// then on.
async fn graph_draft_in_trash(then: Vec<Response>) -> (Fixture<MockGraph>, i64) {
    let sent = "https://graph.microsoft.com/v1.0/me/mailFolders/sentitems/messages/delta?sent";
    let folders = vec![
        folder("inbox", "Inbox"),
        folder("drafts", "Drafts"),
        folder("deleteditems", "Deleted Items"),
        folder("sentitems", "Sent Items"),
    ];
    let mut replies = vec![
        delta(FOLDERS, folders),
        delta(INBOX, vec![]),
        delta(TRASH, vec![graph_draft("deleteditems", "one", "Plan")]),
        delta(DRAFTS, vec![]),
        delta(sent, vec![]),
    ];
    replies.extend((0..4).map(|_| count(0)));
    replies.extend(then);
    let mut f = graph_fixture(replies).await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    (f, id)
}

fn status(status: u16) -> Response {
    Response {
        status,
        body: json!({}),
    }
}

/// A move and a star that never went out hold up no send on Graph either.
#[tokio::test]
async fn a_draft_goes_out_before_changes_that_wait_on_graph() {
    let (mut f, id) = graph_draft_in_trash(vec![
        status(202),
        // The sent message, and its star.
        Response::json(json!({"value": [{"id": "sent"}]})),
        Response::json(json!({"id": "sent"})),
        Response::json(graph_draft("deleteditems", "one", "Plan")),
        status(204),
    ])
    .await;
    f.act(id, ActionKind::Unstar, None).await;
    let target = f.folder_id("Drafts").await;
    f.act(id, ActionKind::Move, Some(target)).await;
    f.send_draft(id).await;
    assert_eq!(f.sends().await, 1);
    f.actions().await;
    assert_eq!(
        changes(&mut f).await,
        [
            "sendMail",
            "messages/sent",
            "mailFolders/deleteditems/messages/stable"
        ]
    );
}

/// Graph made a change to a draft written on here, but its answer got lost.
/// The send waits until the next try learns the version, and the draft goes.
/// One that was edited meanwhile stays.
#[tokio::test]
async fn a_send_waits_for_a_change_whose_answer_was_lost_on_graph() {
    let mime = |text: &str| {
        let raw = format!("From: jo@example.com\r\nSubject: Plan\r\n\r\n{text}");
        Response::json(json!(raw))
    };
    for moves in [true, false] {
        for edited in [false, true] {
            let folder = if moves { "drafts" } else { "deleteditems" };
            let there = || Response::json(graph_draft(folder, "two", "Plan"));
            let mut then = vec![
                mime("Hi"),
                Response::json(graph_draft("deleteditems", "one", "Plan")),
                status(502),
            ];
            if moves {
                then.push(there());
            }
            then.extend([there(), mime(if edited { "Ho" } else { "Hi" })]);
            let version = if moves { "two" } else { "three" };
            let now = || Response::json(graph_draft(folder, version, "Plan"));
            if !moves {
                then.push(now());
            }
            then.extend([status(202), now()]);
            if !edited {
                then.push(status(204));
            }
            let (mut f, id) = graph_draft_in_trash(then).await;
            fetch_body(&f.ctx, &f.config, &f.session.client, id, BodyFetch::Open)
                .await
                .unwrap();
            if moves {
                let target = f.folder_id("Drafts").await;
                f.act(id, ActionKind::Move, Some(target)).await;
            } else {
                f.act(id, ActionKind::Unstar, None).await;
            }
            f.write_draft(id, "Local").await;
            f.actions().await;
            f.send_draft(id).await;
            assert_eq!(f.sends().await, 0);
            f.try_again().await;
            assert_eq!(f.sends().await, 1);
            f.actions().await;
            let mut expected = if moves {
                vec!["messages/stable/move", "sendMail"]
            } else {
                vec!["messages/stable", "messages/stable", "sendMail"]
            };
            let deletion = format!("mailFolders/{folder}/messages/stable");
            if !edited {
                expected.push(&deletion);
            }
            assert_eq!(changes(&mut f).await, expected, "{moves} {edited}");
        }
    }
}

/// Whether a message is read only here.
async fn only_here(f: &Fixture<MockGraph>) -> bool {
    let known = f.ctx.db.read(|conn| {
        let any = "SELECT EXISTS (SELECT 1 FROM read_only_here)";
        Ok(conn.query_row(any, [], |row| row.get(0))?)
    });
    known.await.unwrap()
}

fn refused() -> Response {
    Response {
        status: 400,
        body: Value::Null,
    }
}

/// What the server says of a message that asks for a read receipt.
fn asks_for_receipt() -> Response {
    Response::json(json!({"id":"stable","isRead":false,"isReadReceiptRequested":true}))
}

/// The message in `folder`, not flagged, and read or not there.
fn unflagged(folder: &str, read: bool) -> Value {
    let mut it = message(folder);
    it["flag"]["flagStatus"] = json!("notFlagged");
    it["isRead"] = json!(read);
    it
}

#[tokio::test]
async fn mail_left_unread_on_the_server_stays_read_here() {
    let removed = json!({"id":"stable","@removed":{"reason":"deleted"}});
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Inbox"), folder("archive", "Archive")],
        ),
        delta(INBOX, vec![message("inbox")]),
        delta(ARCHIVE, vec![]),
        count(1),
        count(0),
        // The mark, whether it asks for a receipt, the request alone, the flag.
        refused(),
        asks_for_receipt(),
        refused(),
        Response::json(json!({})),
        // The flag brings it back as unread.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![unflagged("inbox", false)]),
        delta(ARCHIVE, vec![]),
        count(1),
        // So does a move on another device.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(ARCHIVE, vec![unflagged("archive", false)]),
        count(1),
        // Another device reads it, and then marks it unread.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![removed]),
        delta(ARCHIVE, vec![unflagged("archive", true)]),
        count(0),
        count(0),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(ARCHIVE, vec![unflagged("archive", false)]),
        count(1),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::MarkRead, None).await;
    f.act(id, ActionKind::Unstar, None).await;
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert!(only_here(&f).await);

    f.pass().await;
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", true, false)]);
    let unread = f.unread_on_server("Inbox").await;
    assert_eq!(unread, (Some(1), Some(0)), "it isn't unread mail elsewhere");

    f.pass().await;
    assert_eq!(f.messages().await, [kept("Archive", "Plan", true, false)]);
    let unread = f.unread_on_server("Archive").await;
    assert_eq!(unread, (Some(1), Some(0)), "nor after the move");
    assert!(only_here(&f).await);

    f.pass().await;
    assert!(!only_here(&f).await, "read on the server too");
    f.pass().await;
    assert_eq!(f.messages().await, [kept("Archive", "Plan", false, false)]);
    f._server.finish().await;
}

#[tokio::test]
async fn mail_read_only_here_can_be_marked_unread_again() {
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, vec![message("inbox")]),
        count(1),
        refused(),
        asks_for_receipt(),
        refused(),
        Response::json(json!({})),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::MarkRead, None).await;
    f.actions().await;
    assert!(only_here(&f).await);
    f.act(id, ActionKind::MarkUnread, None).await;
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert!(!only_here(&f).await);
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", false, true)]);
    let requests = f._server.finish().await;
    assert_eq!(requests.last().unwrap().body, json!({"isRead":false}));
}

#[tokio::test]
async fn mail_read_only_here_is_no_longer_once_the_server_takes_the_mark() {
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, vec![message("inbox")]),
        count(1),
        refused(),
        asks_for_receipt(),
        refused(),
        Response::json(json!({})),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::MarkRead, None).await;
    f.actions().await;
    assert!(only_here(&f).await);
    // Both go out as one change, which marks it read.
    f.act(id, ActionKind::MarkUnread, None).await;
    f.act(id, ActionKind::MarkRead, None).await;
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    assert!(!only_here(&f).await, "read on the server too");
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", true, true)]);
    let requests = f._server.finish().await;
    assert_eq!(
        requests.last().unwrap().body,
        json!({"isRead":true,"isReadReceiptRequested":false})
    );
}

#[tokio::test]
async fn mail_read_only_here_stays_so_when_marking_it_unread_comes_to_nothing() {
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, vec![message("inbox")]),
        count(1),
        refused(),
        asks_for_receipt(),
        refused(),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![unflagged("inbox", false)]),
        count(1),
        // The server refuses to mark it unread.
        refused(),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![message("inbox")]),
        count(1),
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    f.act(id, ActionKind::MarkRead, None).await;
    f.actions().await;

    f.act(id, ActionKind::MarkUnread, None).await;
    assert!(f.undo().await);
    f.pass().await;
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", true, false)]);
    let unread = f.unread_on_server("Inbox").await;
    assert_eq!(unread, (Some(1), Some(0)), "after Undo");

    f.act(id, ActionKind::MarkUnread, None).await;
    f.actions().await;
    f.pass().await;
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", true, true)]);
    let unread = f.unread_on_server("Inbox").await;
    assert_eq!(unread, (Some(1), Some(0)), "after a refusal");
    f._server.finish().await;
}

#[tokio::test]
async fn marking_a_folder_read_notes_what_stays_unread_on_the_server() {
    let list = |ids: &[&str]| {
        let ids = ids.iter().map(|id| json!({"id":id}));
        Response::json(json!({"value": ids.collect::<Vec<_>>()}))
    };
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, vec![message("inbox")]),
        count(1),
        list(&["stable"]),
        refused(),
        asks_for_receipt(),
        refused(),
        // The first try breaks off here.
        Response {
            status: 503,
            body: Value::Null,
        },
        list(&["stable"]),
        refused(),
        asks_for_receipt(),
        refused(),
        list(&["stable"]),
        list(&[]),
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![message("inbox")]),
        count(1),
    ])
    .await;
    f.pass().await;
    let (account, inbox) = (f.config.id, f.folder_id("Inbox").await);
    let queued = f.ctx.db.write(move |conn| {
        conn.execute("UPDATE messages SET is_read = 1", [])?;
        let payload = json!({"folderId":inbox,"before":now_ms() + 60_000});
        repo::actions::enqueue(
            conn,
            account,
            "mark_folder_read",
            None,
            None,
            &payload,
            None,
        )?;
        Ok(())
    });
    queued.await.unwrap();
    f.actions().await;
    assert!(only_here(&f).await);
    f.try_again().await;
    assert!(f.unfinished().await.is_empty());
    f.pass().await;
    assert_eq!(f.messages().await, [kept("Inbox", "Plan", true, true)]);
    assert_eq!(f.unread_on_server("Inbox").await, (Some(1), Some(0)));
    f._server.finish().await;
}

#[tokio::test]
async fn a_receipt_agreed_to_goes_out_where_the_request_is_kept() {
    let mut asking = message("inbox");
    asking["internetMessageHeaders"] = json!([
        {"name":"From","value":"Jo <jo@example.com>"},
        {"name":"To","value":"ana@example.com"},
        {"name":"Message-ID","value":"<plan@example.com>"},
        {"name":"Disposition-Notification-To","value":"jo@example.com"}
    ]);
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Inbox")]),
        delta(INBOX, vec![asking]),
        count(1),
        refused(),
        Response {
            status: 202,
            body: Value::Null,
        },
    ])
    .await;
    f.pass().await;
    let id = f.message_id("stable").await.unwrap();
    let account = f.config.id;
    let queued = f.ctx.db.write(move |conn| {
        let payload = json!({"send":true,"userAgreed":true});
        repo::actions::enqueue(
            conn,
            account,
            "read_receipt",
            Some(id),
            None,
            &payload,
            None,
        )?;
        Ok(())
    });
    queued.await.unwrap();
    f.actions().await;
    assert!(f.unfinished().await.is_empty());
    let requests = f._server.finish().await;
    let sent = requests.iter().filter(|it| it.path == "/v1.0/me/sendMail");
    assert_eq!(sent.count(), 1);
}

#[tokio::test]
async fn graph_idle_checks_inbox_delta_without_a_tree_scan_and_deduplicates() {
    let item = message("inbox");
    let mut f = graph_fixture(vec![
        delta(
            FOLDERS,
            vec![folder("inbox", "Entrada"), folder("archive", "Archivo")],
        ),
        delta(INBOX, vec![]),
        delta(ARCHIVE, vec![]),
        count(0),
        count(0),
        // An IDLE notification can precede the Graph delta.
        delta(INBOX, vec![]),
        delta(INBOX, vec![item.clone()]),
        count(1),
        delta(INBOX, vec![item]),
        count(1),
    ])
    .await;
    assert!(f.pass().await.inbox_current);
    let shared = push::Shared::default();
    push::inbox(&shared);
    push::inbox(&shared);
    let scope = push::take(&shared);
    assert_eq!(scope, Scope::Inbox);
    assert!(!scope.tree());
    assert!(push::take(&shared).is_empty());
    let empty = f.pass_of(&scope, &HashSet::new()).await;
    assert!(empty.inbox_current);
    assert!(f.messages().await.is_empty());
    for _ in 0..2 {
        let pass = f.pass_of(&Scope::Inbox, &HashSet::new()).await;
        assert!(pass.inbox_current);
        assert_eq!(f.messages().await, [kept("Entrada", "Plan", false, true)]);
    }
    assert_eq!(Scope::Inbox.and(Scope::Everything), Scope::Everything);
}

#[tokio::test]
async fn graph_idle_late_a_never_acknowledges_b() {
    let a = message("inbox");
    let mut b = message("inbox");
    b["id"] = json!("second");
    b["subject"] = json!("Second");
    b["internetMessageId"] = json!("<second@mail.example>");
    let mut f = graph_fixture(vec![
        delta(FOLDERS, vec![folder("inbox", "Entrada")]),
        delta(INBOX, vec![]),
        count(0),
        delta(INBOX, vec![]),
        delta(INBOX, vec![]),
        delta(INBOX, vec![a]),
        count(1),
        delta(INBOX, vec![b]),
        count(2),
    ])
    .await;
    assert!(f.pass().await.inbox_current);
    let shared = push::Shared::default();
    // A and its retry see nothing, B's first pass sees only A. The
    // listener cannot prove which arrival that was, so B also retries.
    for expected in [0, 0, 1, 2] {
        push::inbox(&shared);
        let scope = push::take(&shared);
        assert_eq!(scope, Scope::Inbox);
        assert!(f.pass_of(&scope, &HashSet::new()).await.inbox_current);
        assert_eq!(f.messages().await.len(), expected);
    }
}
