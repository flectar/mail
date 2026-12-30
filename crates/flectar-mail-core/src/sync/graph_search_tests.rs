//! Search on server in a Graph mailbox, over HTTP and into the store.
use super::*;
use crate::models::ServerSearchCursor;
use crate::sync::engine::ServerHits;

#[path = "graph_search_flow_tests.rs"]
mod flow_tests;

const OLD: &str =
    "https://graph.microsoft.com/v1.0/me/mailFolders/old/messages/delta?$deltatoken=old";
const SECOND: &str = "https://graph.microsoft.com/v1.0/me/messages?$search=opaque&$skiptoken=2";

/// A message the server lists, sent and received `days` ago.
fn listed(id: &str, folder: &str, days: i64) -> Value {
    let at = (chrono::Utc::now() - chrono::TimeDelta::days(days)).to_rfc3339();
    let mut value = message(folder);
    value["id"] = json!(id);
    value["subject"] = json!(format!("Subject {id}"));
    value["internetMessageId"] = json!(format!("<{id}@example.com>"));
    value["receivedDateTime"] = json!(at);
    value["sentDateTime"] = json!(at);
    value
}

fn page(next: Option<&str>, values: Vec<Value>) -> Response {
    let mut body = json!({"value": values});
    if let Some(next) = next {
        body["@odata.nextLink"] = json!(next);
    }
    Response::json(body)
}

/// A mailbox with `stable` in its Inbox, a folder "Old" this device doesn't
/// download, and Deleted Items, after its first sync.
async fn searched(replies: Vec<Response>) -> Fixture<MockGraph> {
    let (dir, ctx) = context();
    searched_in(dir, ctx, replies).await
}

async fn searched_in(
    dir: tempfile::TempDir,
    ctx: SyncCtx,
    replies: Vec<Response>,
) -> Fixture<MockGraph> {
    let replies = replies.into_iter().map(|reply| (reply, Pace::AtOnce));
    searched_paced(dir, ctx, replies.collect()).await
}

async fn searched_paced(
    dir: tempfile::TempDir,
    ctx: SyncCtx,
    replies: Vec<(Response, Pace)>,
) -> Fixture<MockGraph> {
    let first = vec![
        delta(
            FOLDERS,
            vec![
                folder("inbox", "Inbox"),
                folder("deleteditems", "Trash"),
                folder("old", "Old"),
            ],
        ),
        delta(INBOX, vec![listed("stable", "inbox", 1)]),
        delta(TRASH, vec![]),
        count(1),
        count(0),
    ];
    let first = first.into_iter().map(|reply| (reply, Pace::AtOnce));
    let mut f = graph_fixture_in(dir, ctx, first.chain(replies).collect()).await;
    f.config.settings.unsynced_folders.insert("Old".into());
    crate::db::testutil::store_settings(&f.ctx.db, &f.config).await;
    f.pass().await;
    f
}

async fn search_from(
    f: &Fixture<MockGraph>,
    query: &str,
    cursor: &ServerSearchCursor,
    limit: usize,
) -> Result<ServerHits> {
    search_while(f, query, cursor, limit, in_time(), &|| true).await
}

fn in_time() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(600)
}

async fn search_while(
    f: &Fixture<MockGraph>,
    query: &str,
    cursor: &ServerSearchCursor,
    limit: usize,
    until: tokio::time::Instant,
    goes_on: &(dyn Fn() -> bool + Sync),
) -> Result<ServerHits> {
    let tree = crate::search::parse(query).tree.unwrap();
    let mut found = super::super::super::search::Found::new(f.live_since);
    super::super::super::search::search_server(
        &f.ctx,
        &f.config,
        &f.session.client,
        &tree,
        cursor,
        limit,
        until,
        &mut found,
        goes_on,
    )
    .await
}

/// The server's ids of the messages of `hits`.
async fn found(f: &Fixture<MockGraph>, hits: &ServerHits) -> Vec<String> {
    let ids = hits.message_ids.clone();
    f.ctx
        .db
        .read(move |conn| {
            ids.iter()
                .map(|id| {
                    Ok(conn.query_row(
                        "SELECT ews_id FROM messages WHERE id = ?1",
                        [id],
                        |row| row.get(0),
                    )?)
                })
                .collect()
        })
        .await
        .unwrap()
}

async fn rows(f: &Fixture<MockGraph>) -> i64 {
    f.ctx
        .db
        .read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM messages", [], |row| row.get(0))?))
        .await
        .unwrap()
}

/// A query parameter of a request, decoded.
fn parameter(path: &str, name: &str) -> Option<String> {
    url::Url::parse(&format!("https://graph.microsoft.com{path}"))
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

#[tokio::test]
async fn a_search_brings_mail_of_every_folder_once_and_the_sync_knows_it() {
    let first = || {
        page(
            Some(SECOND),
            vec![
                listed("stable", "inbox", 1),
                listed("trashed", "deleteditems", 2),
                listed("a", "inbox", 200),
                listed("b", "old", 300),
                listed("c", "old", 400),
            ],
        )
    };
    let mut f = searched(vec![
        first(),
        first(),
        page(None, vec![listed("d", "inbox", 500)]),
        // The mail before the oldest of a run, which has nothing more.
        page(None, vec![listed("d", "inbox", 500)]),
        // The next sync: a changed, and b moved to the Inbox.
        delta(FOLDERS, vec![]),
        delta(
            INBOX,
            vec![listed("a", "inbox", 200), listed("b", "inbox", 300)],
        ),
        delta(TRASH, vec![]),
        count(3),
        // Old is checked when it's opened: b left it and c is there.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![]),
        delta(TRASH, vec![]),
        delta(OLD, vec![listed("c", "old", 400)]),
        count(1),
    ])
    .await;
    f.events();

    let hits = search_from(&f, "plan", &ServerSearchCursor::default(), 2)
        .await
        .unwrap();
    // Trash stays out, and the page's last message is for the next one.
    assert_eq!(found(&f, &hits).await, ["stable", "a", "b"]);
    assert!(
        !f.events()
            .iter()
            .any(|event| matches!(event, CoreEvent::MailNew { .. }))
    );
    let hits = search_from(&f, "plan", &hits.next.unwrap(), 2)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["stable", "a", "b", "c", "d"]);
    let hits = search_from(&f, "plan", &hits.next.unwrap(), 2)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["d"]);
    assert!(hits.next.is_none());
    assert_eq!(rows(&f).await, 5);
    let place = async |id: &str| {
        let id = f.message_id(id).await.unwrap();
        f.ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT f.path, m.body_state FROM messages m
                     JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1",
                    [id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
                )?)
            })
            .await
            .unwrap()
    };
    assert_eq!(place("a").await, ("Inbox".into(), "none".into()));
    assert_eq!(place("b").await, ("Old".into(), "none".into()));

    let before = (
        f.message_id("a").await,
        f.message_id("b").await,
        f.message_id("c").await,
    );
    f.pass().await;
    let old = f.folder_id("Old").await;
    f.pass_checking(&HashSet::from([old])).await;
    assert_eq!(rows(&f).await, 5);
    let after = (
        f.message_id("a").await,
        f.message_id("b").await,
        f.message_id("c").await,
    );
    assert_eq!(after, before);
    let b = f
        .messages()
        .await
        .into_iter()
        .find(|kept| kept.1 == "Subject b")
        .unwrap();
    assert_eq!(b.0, "Inbox");

    let requests = f._server.finish().await;
    let searches = requests
        .iter()
        .filter(|request| request.path.starts_with("/v1.0/me/messages?"))
        .collect::<Vec<_>>();
    assert_eq!(searches.len(), 4);
    for request in &searches {
        assert!(request.headers.contains("IdType=\"ImmutableId\""));
    }
    let words = "(plan* OR recipients:plan*)";
    assert_eq!(
        parameter(&searches[0].path, "$search"),
        Some(format!("\"{words}\""))
    );
    assert_eq!(parameter(&searches[0].path, "$top"), Some("2".into()));
    assert_eq!(parameter(&searches[0].path, "$orderby"), None);
    assert_eq!(searches[1].path, searches[0].path);
    assert!(searches[2].path.ends_with("$skiptoken=2"));
    let day = (chrono::Utc::now() - chrono::TimeDelta::days(499)).format("%Y-%m-%d");
    assert_eq!(
        parameter(&searches[3].path, "$search"),
        Some(format!("\"{words} AND sent<={day}\""))
    );
}

/// A rule that marks mail as read when its subject has `subject`, and its
/// text has `body` unless that's empty.
async fn mark_read(f: &Fixture<MockGraph>, subject: &str, body: &str) {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let condition = |field, value: &str| RuleCondition {
        field,
        header: String::new(),
        op: RuleOp::Contains,
        value: value.into(),
        negate: false,
    };
    let mut conditions = vec![condition(RuleField::Subject, subject)];
    if !body.is_empty() {
        conditions.push(condition(RuleField::Body, body));
    }
    let rule = MailRule {
        id: 0,
        account_id: Some(f.config.id),
        name: subject.into(),
        enabled: true,
        match_all: true,
        conditions,
        actions: vec![RuleAction::MarkRead],
        stop: false,
    };
    f.ctx
        .db
        .write(move |conn| repo::rules::save(conn, &rule, now_ms()).map(drop))
        .await
        .unwrap();
}

#[tokio::test]
async fn new_mail_a_search_meets_before_the_sync_arrives_once() {
    let new = || {
        ["plain", "sorted", "waits"]
            .map(|id| listed(id, "inbox", 0))
            .to_vec()
    };
    let mut results = new();
    // History, which neither the rules nor a notification are for.
    results.push(listed("sorted-before", "inbox", 90));
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nSubject: Subject waits\r\n\r\nHello";
    let mut f = searched(vec![
        page(None, results),
        page(None, vec![]),
        Response::json(json!(raw)),
        delta(FOLDERS, vec![]),
        delta(INBOX, new()),
        delta(TRASH, vec![]),
        count(3),
    ])
    .await;
    mark_read(&f, "sorted", "").await;
    mark_read(&f, "waits", "Hello").await;
    f.events();

    let hits = search_from(&f, "plan", &ServerSearchCursor::default(), 10)
        .await
        .unwrap();
    assert_eq!(
        found(&f, &hits).await,
        ["plain", "sorted", "waits", "sorted-before"]
    );
    let plain = f.message_id("plain").await.unwrap();
    let thread = f.thread_of(plain).await;
    assert_eq!(f.announced(), [thread]);
    let arrived = [
        kept("Inbox", "Subject plain", false, true),
        kept("Inbox", "Subject sorted", true, true),
        kept("Inbox", "Subject sorted-before", false, true),
        kept("Inbox", "Subject stable", false, true),
        kept("Inbox", "Subject waits", true, true),
    ];
    assert_eq!(f.messages().await, arrived);
    assert_eq!(f.unfinished().await.len(), 2);

    // The sync comes to the same mail, and leaves it be.
    f.pass().await;
    assert!(f.announced().is_empty());
    assert_eq!(f.messages().await, arrived);
    assert_eq!(f.unfinished().await.len(), 2);
    f._server.finish().await;
}

#[tokio::test]
async fn a_search_while_a_folder_is_still_listed_tells_only_of_mail_that_just_came_in() {
    let results = || {
        vec![
            listed("new", "inbox", 0),
            listed("yesterday", "inbox", 1),
            listed("history", "inbox", 90),
        ]
    };
    let mut f = searched(vec![
        page(None, results()),
        page(None, vec![]),
        // The next pass reads the newest mail, then the rest of the listing.
        delta(FOLDERS, vec![]),
        page(None, results()),
        delta(INBOX, results()),
        delta(TRASH, vec![]),
        count(4),
    ])
    .await;
    f.ctx
        .db
        .write(|conn| {
            conn.execute(
                "UPDATE folders SET ews_listing = 1 WHERE path = 'Inbox'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    f.events();
    let unnamed = async |f: &Fixture<MockGraph>| {
        let inbox = f.folder_id("Inbox").await;
        f.ctx
            .db
            .read(move |conn| repo::ews::unlisted(conn, inbox, 0, None, 10))
            .await
            .unwrap()
            .into_iter()
            .map(|(_, id)| id)
            .collect::<Vec<_>>()
    };

    let start = ServerSearchCursor::default();
    let hits = search_from(&f, "plan", &start, 10).await.unwrap();
    assert_eq!(found(&f, &hits).await, ["new", "yesterday", "history"]);
    let new = f.message_id("new").await.unwrap();
    assert_eq!(f.announced(), [f.thread_of(new).await]);
    // The listing has still to name them, so none of them ends the reading of
    // newer mail.
    assert_eq!(unnamed(&f).await, ["new", "yesterday", "history"]);

    f.pass().await;
    assert!(f.announced().is_empty());
    assert_eq!(f.message_id("new").await, Some(new));
    assert_eq!(rows(&f).await, 4);
    assert!(unnamed(&f).await.is_empty());
    f._server.finish().await;
}

/// The app was closed while the Inbox was being listed, and mail came in. Its
/// place in the listing is passed, so a search that meets it first has the
/// rules sort it, silently, as the sync would.
#[tokio::test]
async fn mail_that_came_in_behind_a_listing_is_sorted_when_a_search_meets_it() {
    let mut missed = listed("missed", "inbox", 0);
    let at = (chrono::Utc::now() - chrono::TimeDelta::hours(12)).to_rfc3339();
    missed["receivedDateTime"] = json!(at);
    let mut f = searched(vec![
        page(None, vec![missed, listed("missed-not", "inbox", 90)]),
        page(None, vec![]),
    ])
    .await;
    f.ctx
        .db
        .write(|conn| {
            conn.execute(
                "UPDATE folders SET ews_listing = 1 WHERE path = 'Inbox'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    mark_read(&f, "missed", "").await;
    f.events();
    let hits = search_from(&f, "plan", &ServerSearchCursor::default(), 10)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["missed", "missed-not"]);
    assert!(f.announced().is_empty());
    assert_eq!(
        f.messages().await,
        [
            kept("Inbox", "Subject missed", true, true),
            kept("Inbox", "Subject missed-not", false, true),
            kept("Inbox", "Subject stable", false, true),
        ]
    );
    f._server.finish().await;
}

/// A listing that has no page yet has named nothing. The date of a message
/// that was moved in meanwhile doesn't tell what is new.
#[tokio::test]
async fn mail_found_before_a_listing_has_its_first_page_is_history() {
    let mut f = searched(vec![
        page(None, vec![listed("later", "inbox", 90)]),
        page(None, vec![]),
    ])
    .await;
    let inbox = f.folder_id("Inbox").await;
    f.ctx
        .db
        .write(move |conn| {
            repo::ews::begin_listing(conn, inbox, None)?;
            // As a message moved in from another folder is kept.
            let year_ago = now_ms() - 365 * 24 * 60 * 60 * 1000;
            conn.execute(
                "UPDATE messages SET ews_unlisted = 0, date = ?1, internal_date = ?1
                 WHERE ews_id = 'stable'",
                [year_ago],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    mark_read(&f, "later", "").await;
    let hits = search_from(&f, "plan", &ServerSearchCursor::default(), 10)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["later"]);
    assert_eq!(
        f.messages().await,
        [
            kept("Inbox", "Subject later", false, true),
            kept("Inbox", "Subject stable", false, true),
        ]
    );
    f._server.finish().await;
}

#[tokio::test]
async fn mail_a_search_finds_in_an_ignored_conversation_stays_quiet() {
    // Headers count only when they name the message, and a new subject would
    // start a conversation of its own.
    let answer = |id: &str, subject: &str, days| {
        let mut value = listed(id, "inbox", days);
        value["subject"] = json!(subject);
        value["internetMessageHeaders"] = json!([
            {"name": "Message-ID", "value": format!("<{id}@example.com>")},
            {"name": "References", "value": "<stable@example.com>"},
        ]);
        value
    };
    let mut f = searched(vec![
        page(
            None,
            vec![
                answer("new", "Re: Subject stable", 0),
                answer("history", "Fwd: Subject stable", 90),
            ],
        ),
        page(None, vec![]),
    ])
    .await;
    let thread = f.thread_of(f.message_id("stable").await.unwrap()).await;
    f.ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let mut done = crate::ignored_mail::Ignoring::default();
            assert!(crate::ignored_mail::ignore_thread(&tx, thread, &mut done)?);
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    f.events();

    let start = ServerSearchCursor::default();
    let hits = search_from(&f, "plan", &start, 10).await.unwrap();
    assert_eq!(found(&f, &hits).await, ["new", "history"]);
    assert!(f.announced().is_empty());
    assert_eq!(
        f.messages().await,
        [
            kept("Inbox", "Fwd: Subject stable", false, true),
            kept("Inbox", "Re: Subject stable", true, true),
            kept("Inbox", "Subject stable", false, true),
        ]
    );
    // Both belong to the choice from now on, as mail that the sync brings.
    let ignored = f.ctx.db.read(|conn| {
        let mut statement =
            conn.prepare("SELECT message_id FROM ignored_message_ids ORDER BY message_id")?;
        let ids = statement.query_map([], |row| row.get::<_, String>(0))?;
        Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
    });
    assert_eq!(
        ignored.await.unwrap(),
        ["history", "new", "stable"].map(|id| format!("{id}@example.com"))
    );
    f._server.finish().await;
}

#[test]
fn a_message_on_its_way_out_is_not_found() {
    let tree = crate::search::parse("plan").tree.unwrap();
    let mut item = Item {
        message_flags: Some(0),
        ..Item::default()
    };
    let wanted = super::super::super::search::wanted;
    assert!(wanted(&tree, &item, Some(roles::SENT)));
    // PidTagMessageFlags with mfUnsent and mfSubmitted.
    item.message_flags = Some(0x000c);
    assert!(!wanted(&tree, &item, Some(roles::SENT)));
}

#[tokio::test]
async fn what_a_search_cant_ask_is_checked_and_a_named_folder_is_searched_alone() {
    let mut read = listed("read", "inbox", 90);
    read["isRead"] = json!(true);
    let mut f = searched(vec![
        page(None, vec![read, listed("unread", "old", 91)]),
        page(None, vec![]),
        page(None, vec![listed("trashed", "deleteditems", 92)]),
    ])
    .await;
    let start = ServerSearchCursor::default();
    let hits = search_from(&f, "plan is:unread", &start, 10).await.unwrap();
    assert_eq!(found(&f, &hits).await, ["unread"]);
    assert!(hits.next.is_none());
    let hits = search_from(&f, "in:trash is:starred", &start, 10)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["trashed"]);
    assert!(hits.next.is_none());
    // No message is in two folders, and this mailbox has no Spam.
    for query in ["in:trash in:inbox plan", "in:spam plan", "-in:anywhere"] {
        let hits = search_from(&f, query, &start, 10).await.unwrap();
        assert!(
            hits.message_ids.is_empty() && hits.next.is_none(),
            "{query}"
        );
    }
    let requests = f._server.finish().await;
    let last = &requests.last().unwrap().path;
    assert!(last.starts_with("/v1.0/me/mailFolders/deleteditems/messages?"));
    assert_eq!(
        parameter(last, "$filter").unwrap(),
        "receivedDateTime ge 1900-01-01T00:00:00Z and flag/flagStatus eq 'flagged'"
    );
    assert_eq!(
        parameter(last, "$orderby").unwrap(),
        "receivedDateTime desc"
    );
    assert_eq!(parameter(last, "$search"), None);
}

#[tokio::test]
async fn a_folder_made_since_the_last_sync_is_placed_for_what_is_found_in_it() {
    let names = WELL_KNOWN
        .into_iter()
        .chain(["archive", SYNC_ISSUES])
        .map(|name| Response::json(json!({"id": name})));
    let mut replies = vec![page(
        None,
        vec![
            listed("new", "projects", 90),
            listed("report", "hidden", 91),
        ],
    )];
    replies.extend(names);
    replies.push(delta(FOLDERS, vec![folder("projects", "Projects")]));
    replies.push(page(None, vec![]));
    let mut f = searched(replies).await;
    let hits = search_from(&f, "plan", &ServerSearchCursor::default(), 10)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["new"]);
    assert!(f.message_id("report").await.is_none());
    assert!(f.folder_id("Projects").await > 0);
    f._server.finish().await;
}

#[tokio::test]
async fn a_message_the_server_cant_give_does_not_end_the_search() {
    let mut broken = listed("broken", "inbox", 90);
    broken["isRead"] = Value::Null;
    let mut f = searched(vec![
        page(None, vec![broken, listed("a", "inbox", 91)]),
        Response {
            status: 500,
            body: json!({}),
        },
        page(None, vec![]),
    ])
    .await;
    let hits = search_from(&f, "plan", &ServerSearchCursor::default(), 10)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["a"]);
    f._server.finish().await;
}

#[tokio::test]
async fn a_run_of_results_that_cant_go_on_says_so() {
    let kept = || page(None, vec![listed("stable", "inbox", 1)]);
    let mut f = searched(vec![kept(), kept()]).await;
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut cursor = ServerSearchCursor {
        sent_until: Some(today),
        ..ServerSearchCursor::default()
    };
    let hits = search_from(&f, "plan", &cursor, 10).await.unwrap();
    assert!(hits.next.is_none());
    // Graph gave its 1,000 and all of them are from the last two days.
    cursor.position = 999;
    let error = search_from(&f, "plan", &cursor, 10).await.unwrap_err();
    assert!(error.to_string().contains("too many messages"), "{error}");
    f._server.finish().await;
}

#[tokio::test]
async fn opening_mail_does_not_wait_for_a_search() {
    let (dir, ctx) = context();
    // The server never ends its answer to the search.
    let slow = page(None, vec![listed("a", "inbox", 90)]);
    let f = searched_paced(dir, ctx, vec![(slow, Pace::Stops)]).await;
    let (tx, rx) = mpsc::channel(4);
    let actor = tokio::spawn(body_actor(f.ctx.clone(), f.config.clone(), rx));
    let (complete, mut found) = oneshot::channel();
    tx.send(PriorityFetchCmd::Search {
        tree: crate::search::parse("plan").tree.unwrap(),
        cursor: ServerSearchCursor::default(),
        limit: 10,
        complete,
    })
    .await
    .unwrap();
    // One that isn't here needs no server to say so.
    let (complete, opened) = oneshot::channel();
    tx.send(PriorityFetchCmd::Attachment {
        attachment_id: 404,
        complete,
    })
    .await
    .unwrap();
    let opened = tokio::time::timeout(std::time::Duration::from_secs(10), opened).await;
    let opened = opened.expect("opening waited for the search").unwrap();
    assert!(opened.is_err());
    assert!(found.try_recv().is_err());
    actor.abort();
}

#[tokio::test]
async fn a_search_nobody_waits_for_ends_before_its_next_page() {
    let mut f = searched(vec![page(Some(SECOND), vec![listed("a", "inbox", 90)])]).await;
    let looks = std::sync::atomic::AtomicUsize::new(0);
    let once = || looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
    let hits = search_while(
        &f,
        "plan",
        &ServerSearchCursor::default(),
        10,
        in_time(),
        &once,
    )
    .await
    .unwrap();
    assert!(hits.message_ids.is_empty() && hits.next.is_none());
    assert_eq!(rows(&f).await, 1);
    f._server.finish().await;
}

#[tokio::test]
async fn a_search_out_of_time_keeps_what_it_found_and_goes_on_from_there() {
    let mut f = searched(vec![
        page(Some(SECOND), vec![listed("a", "inbox", 90)]),
        page(None, vec![listed("b", "inbox", 91)]),
        page(None, vec![]),
    ])
    .await;
    let start = ServerSearchCursor::default();
    let now = tokio::time::Instant::now();
    let hits = search_while(&f, "plan", &start, 10, now, &|| true)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["a"]);
    let next = hits.next.expect("the search told no place to go on from");
    let hits = search_from(&f, "plan", &next, 10).await.unwrap();
    assert_eq!(found(&f, &hits).await, ["b"]);
    assert!(hits.next.is_none());
    f._server.finish().await;
}

#[tokio::test]
async fn a_search_asks_for_no_further_page_once_the_account_waits() {
    let mut f = searched(vec![page(Some(SECOND), vec![listed("a", "inbox", 90)])]).await;
    let pace = f.ctx.pace.account(f.config.id);
    let looks = std::sync::atomic::AtomicUsize::new(0);
    // The sync is told to wait while the first page comes.
    let told_to_wait = || {
        if looks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
            pace.limited(&CoreError::RateLimited {
                service: "Microsoft".into(),
                kind: crate::error::LimitKind::Requests,
                retry_after: Some(Duration::from_secs(600)),
                detail: "later".into(),
            });
        }
        true
    };
    let start = ServerSearchCursor::default();
    let hits = search_while(&f, "plan", &start, 10, in_time(), &told_to_wait)
        .await
        .unwrap();
    assert_eq!(found(&f, &hits).await, ["a"]);
    // With nothing found, the search says why.
    let next = hits.next.expect("the search told no place to go on from");
    let refused = search_from(&f, "plan", &next, 10).await.unwrap_err();
    assert_eq!(refused.to_string(), pace.paused().unwrap().reason);
    f._server.finish().await;
}

#[tokio::test]
async fn a_search_waits_when_the_server_asks_and_reports_a_refusal() {
    let status = |status| Response {
        status,
        body: json!({"error": {"message": "private response"}}),
    };
    let mut f = searched(vec![status(403), status(429)]).await;
    let (tx, rx) = mpsc::channel(4);
    let actor = tokio::spawn(body_actor(f.ctx.clone(), f.config.clone(), rx));
    let search = async || {
        let (complete, answer) = oneshot::channel();
        tx.send(PriorityFetchCmd::Search {
            tree: crate::search::parse("plan").tree.unwrap(),
            cursor: ServerSearchCursor::default(),
            limit: 10,
            complete,
        })
        .await
        .unwrap();
        answer.await.unwrap().unwrap_err()
    };
    let refused = search().await;
    assert!(refused.contains("denied mailbox access"), "{refused}");
    assert!(!refused.contains("private"));
    assert!(f.ctx.pace.account(f.config.id).paused().is_none());
    search().await;
    let pause = f.ctx.pace.account(f.config.id).paused().unwrap();
    // While the account waits, nothing goes to the server.
    assert_eq!(search().await, pause.reason);
    assert_eq!(rows(&f).await, 1);
    drop(tx);
    actor.await.unwrap();
    f._server.finish().await;
}
