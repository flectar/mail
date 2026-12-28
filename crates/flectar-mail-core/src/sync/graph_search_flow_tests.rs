//! What a user who searches an Outlook account on the server meets: the calls
//! the app makes, through the core and the account's reader, to the Graph
//! test server.
use super::*;
use crate::Core;
use crate::agent_server_search::{AccountProgress, AgentServerPage};
use crate::graph::test_server::grant;
use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp, ServerSearchPage};
use crate::sync::engine::AccountHandle;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};

/// The app's core with one Outlook account, after its first sync.
struct App {
    f: Fixture<MockGraph>,
    core: Core,
    /// What the core tells the account's sync, which the tests run as passes
    /// of the fixture.
    told: mpsc::Receiver<SyncCmd>,
}

async fn app(replies: Vec<Response>) -> App {
    let dir = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir.path()), credentials)
        .await
        .unwrap();
    let mut f = searched_in(dir, core.sync_ctx(), replies).await;
    let (tx, told) = mpsc::channel(8);
    let (body_tx, body_rx) = mpsc::channel(4);
    let reader = tokio::spawn(body_actor(f.ctx.clone(), f.config.clone(), body_rx));
    core.handles.write().await.insert(
        f.config.id,
        AccountHandle::for_test_workers(f.config.id, tx, body_tx, reader),
    );
    f.events();
    App { f, core, told }
}

impl App {
    /// **Search on server**, or **Search further** from the cursor of `last`.
    async fn search(
        &self,
        query: &str,
        last: Option<&ServerSearchPage>,
        limit: usize,
    ) -> ServerSearchPage {
        let cursors = last.map(|page| page.cursors.clone()).unwrap_or_default();
        self.core
            .search_server(query.into(), vec![self.f.config.id], cursors, limit)
            .await
            .unwrap()
    }

    /// The search of an agent that may read the folders `readable`, or its
    /// next page after `last`: up to `limit` messages.
    async fn agent_search(
        &self,
        query: &str,
        last: Option<AgentServerPage>,
        readable: &[i64],
        limit: usize,
    ) -> AgentServerPage {
        let accounts = match last {
            Some(page) => page.next.unwrap(),
            None => vec![(self.f.config.id, AccountProgress::default())],
        };
        let page = self
            .core
            .agent_search_servers(query, accounts, readable.to_vec(), limit)
            .await
            .unwrap();
        assert!(page.problems.is_empty(), "{:?}", page.problems);
        page
    }

    /// The subjects the mail list shows for `query`, newest first.
    async fn listed(&self, query: &str) -> Vec<String> {
        let mut subjects = Vec::new();
        let mut cursor = None;
        loop {
            let page = self
                .core
                .search_messages_page(query.into(), Some(self.f.config.id), cursor, 100)
                .await
                .unwrap();
            subjects.extend(page.messages.into_iter().map(|message| message.subject));
            cursor = page.next_cursor;
            if cursor.is_none() {
                return subjects;
            }
        }
    }
}

fn subjects(page: &ServerSearchPage) -> Vec<&str> {
    let messages = page.messages.iter();
    messages.map(|message| message.subject.as_str()).collect()
}

fn removed(id: &str) -> Value {
    json!({"id": id, "@removed": {"reason": "deleted"}})
}

/// The requests that start a run of `$search`, by what they look for.
fn asked_for(requests: &[crate::graph::test_server::Request]) -> Vec<String> {
    let requests = requests.iter();
    requests
        .filter(|request| !request.path.contains("skiptoken"))
        .filter_map(|request| parameter(&request.path, "$search"))
        .collect()
}

#[tokio::test]
async fn found_mail_of_a_folder_not_downloaded_opens_with_its_text() {
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nSubject: Subject b\r\n\r\nThe plan is in the old folder.";
    let mut app = app(vec![
        page(None, vec![listed("b", "old", 300)]),
        page(None, vec![listed("b", "old", 300)]),
        Response::json(json!(raw)),
    ])
    .await;
    // Nothing here has the word.
    assert!(app.listed("plan").await.is_empty());

    let page = app.search("plan", None, 25).await;
    assert_eq!(subjects(&page), ["Subject b"]);
    assert_eq!(page.threads.len(), 1);
    assert!(page.failed.is_empty() && page.cursors.is_empty());
    assert_eq!(app.listed("plan").await, ["Subject b"]);

    // The reader opens it, and shows the text once it's here.
    let found = &page.messages[0];
    let opened = app.core.get_body(found.id).await.unwrap();
    assert!(opened.text_body.is_none() && opened.body_failure.is_none());
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if let CoreEvent::MailUpdated { thread_ids } = app.f.events.recv().await.unwrap()
                && thread_ids.contains(&found.thread_id)
                && app.core.get_body(found.id).await.unwrap().body_state == "cached"
            {
                break;
            }
        }
    })
    .await
    .expect("the text never came");
    let shown = app.core.get_body(found.id).await.unwrap();
    let text = shown.text_body.unwrap();
    assert!(text.contains("The plan is in the old folder."), "{text}");
    assert_eq!(app.listed("plan").await, ["Subject b"]);

    let requests = app.f._server.finish().await;
    assert_eq!(requests.last().unwrap().path, "/v1.0/me/messages/b/$value");
}

/// The pages Graph gives for one `$search` that finds `messages`.
fn run(name: &str, messages: &[Value]) -> Vec<Response> {
    let pages = messages.chunks(100).collect::<Vec<_>>();
    let last = pages.len() - 1;
    let pages = pages.into_iter().enumerate();
    pages
        .map(|(at, values)| {
            let next = format!(
                "https://graph.microsoft.com/v1.0/me/messages?$search=opaque&$skiptoken={name}-{at}"
            );
            page((at < last).then_some(next.as_str()), values.to_vec())
        })
        .collect()
}

#[tokio::test]
async fn searching_past_a_thousand_results_brings_each_message_once() {
    let newest = Utc::now() - TimeDelta::days(100);
    let day = |message: &Value| -> NaiveDate {
        let sent = message["sentDateTime"].as_str().unwrap();
        DateTime::parse_from_rfc3339(sent).unwrap().date_naive()
    };
    let all = (0..1060)
        .map(|at| {
            let mut one = listed(&format!("r{at}"), "old", 100);
            let sent = (newest - TimeDelta::minutes(30 * at)).to_rfc3339();
            one["sentDateTime"] = json!(sent);
            one["receivedDateTime"] = json!(sent);
            one
        })
        .collect::<Vec<_>>();
    let until = |last: NaiveDate| {
        let within = all.iter().filter(|message| day(message) <= last);
        within.cloned().collect::<Vec<_>>()
    };
    // Graph stops at 1,000. The days end in UTC, with one of room, so the next
    // searches meet some of the same mail again.
    let second = day(&all[999]) + TimeDelta::days(1);
    let third = day(&all[1059]) + TimeDelta::days(1);
    let again = until(second);
    assert!(again.len() > 60 && again.len() < 1000);
    let mut replies = run("first", &all[..1000]);
    replies.extend(run("second", &again));
    replies.extend(run("third", &until(third)));
    let mut app = app(replies).await;

    let mut last: Option<ServerSearchPage> = None;
    let mut searches = 0;
    loop {
        let page = app.search("plan", last.as_ref(), 100).await;
        assert!(page.failed.is_empty(), "{:?}", page.failed);
        let mut ids = page.messages.iter().map(|it| it.id).collect::<Vec<_>>();
        let found = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), found);
        searches += 1;
        let more = !page.cursors.is_empty();
        last = Some(page);
        if !more {
            break;
        }
        assert!(searches < 20, "the search never ends");
    }
    // The list has them all, once each, newest first.
    let expected = (0..1060)
        .map(|at| format!("Subject r{at}"))
        .collect::<Vec<_>>();
    assert_eq!(app.listed("plan").await, expected);
    assert_eq!(rows(&app.f).await, 1061);

    let requests = app.f._server.finish().await;
    let words = "(plan* OR recipients:plan*)";
    assert_eq!(
        asked_for(&requests),
        [
            format!("\"{words}\""),
            format!("\"{words} AND sent<={second}\""),
            format!("\"{words} AND sent<={third}\""),
        ]
    );
}

#[tokio::test]
async fn an_exchange_server_account_is_named_beside_the_outlook_results() {
    let mut app = app(vec![
        page(None, vec![listed("a", "inbox", 200)]),
        page(None, vec![]),
    ])
    .await;
    let outlook = app.f.config.id;
    let exchange = outlook + 1;
    app.core
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO accounts (id, email, provider, auth_kind, username,
                 incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                 mail_protocol, ews_url, settings_json)
                 VALUES (?1, 'ana@one.example', 'generic', 'password', 'ana', '', 0,
                         '', 0, 0, 'exchange', 'https://mail.one.example/ews', '{}')",
                [exchange],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let page = app
        .core
        .search_server("plan".into(), vec![outlook, exchange], Vec::new(), 25)
        .await
        .unwrap();
    assert_eq!(subjects(&page), ["Subject a"]);
    assert_eq!(page.unsearchable, [exchange]);
    assert!(page.failed.is_empty() && page.cursors.is_empty());
    app.f._server.finish().await;
}

#[tokio::test]
async fn mail_a_search_found_that_moved_since_stays_one_message_and_tells_of_nothing_more() {
    let mut app = app(vec![
        page(
            None,
            vec![listed("new", "inbox", 0), listed("history", "old", 300)],
        ),
        page(None, vec![]),
        // On another device, new went to Trash and history to the Inbox.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![removed("new"), listed("history", "inbox", 300)]),
        Response::json(listed("new", "deleteditems", 0)),
        delta(TRASH, vec![listed("new", "deleteditems", 0)]),
        count(2),
        count(1),
        // The user searches again.
        page(
            None,
            vec![
                listed("new", "deleteditems", 0),
                listed("history", "inbox", 300),
            ],
        ),
        page(None, vec![]),
    ])
    .await;
    let page = app.search("plan", None, 25).await;
    assert_eq!(subjects(&page), ["Subject new", "Subject history"]);
    // Only new mail is told of.
    assert_eq!(app.f.announced(), [page.messages[0].thread_id]);
    let history = page.messages[1].id;

    app.f.pass().await;
    assert!(app.f.announced().is_empty());
    let kept_now = [
        kept("Inbox", "Subject history", false, true),
        kept("Inbox", "Subject stable", false, true),
        kept("Trash", "Subject new", false, true),
    ];
    assert_eq!(app.f.messages().await, kept_now);
    assert_eq!(app.f.message_id("history").await, Some(history));
    assert_eq!(app.listed("plan").await, ["Subject history"]);

    let page = app.search("plan", None, 25).await;
    assert_eq!(subjects(&page), ["Subject history"]);
    assert!(app.f.announced().is_empty());
    assert_eq!(app.f.messages().await, kept_now);
    app.f._server.finish().await;
}

#[tokio::test]
async fn a_rule_files_new_mail_a_search_meets_first_here_and_on_the_server() {
    let mut app = app(vec![
        page(
            None,
            vec![
                listed("filed", "inbox", 0),
                listed("filed-before", "inbox", 90),
            ],
        ),
        page(None, vec![]),
        Response {
            status: 201,
            body: json!({"id": "filed"}),
        },
        // The next sync finds that the message left the Inbox.
        delta(FOLDERS, vec![]),
        delta(INBOX, vec![removed("filed")]),
        delta(TRASH, vec![]),
        count(1),
    ])
    .await;
    let folder = app.f.folder_id("Old").await;
    let rule = MailRule {
        id: 0,
        account_id: Some(app.f.config.id),
        name: "File".into(),
        enabled: true,
        match_all: true,
        conditions: vec![RuleCondition {
            field: RuleField::Subject,
            header: String::new(),
            op: RuleOp::Contains,
            value: "filed".into(),
            negate: false,
        }],
        actions: vec![RuleAction::Move { folder }],
        stop: false,
    };
    app.core
        .db
        .write(move |conn| repo::rules::save(conn, &rule, now_ms()).map(drop))
        .await
        .unwrap();

    let page = app.search("plan", None, 25).await;
    assert_eq!(subjects(&page), ["Subject filed", "Subject filed-before"]);
    let filed = [
        kept("Inbox", "Subject filed-before", false, true),
        kept("Inbox", "Subject stable", false, true),
        kept("Old", "Subject filed", false, true),
    ];
    assert_eq!(app.f.messages().await, filed);
    // The sync hears at once that the server has to move it too.
    assert!(matches!(app.told.try_recv(), Ok(SyncCmd::RunActions)));
    app.f.actions().await;
    assert!(app.f.unfinished().await.is_empty());

    app.f.pass().await;
    assert_eq!(app.f.messages().await, filed);
    assert!(app.f.announced().is_empty());
    let requests = app.f._server.finish().await;
    let writes = requests.iter().filter(|request| request.method != "GET");
    let writes = writes.collect::<Vec<_>>();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].path, "/v1.0/me/messages/filed/move");
    assert_eq!(writes[0].body["destinationId"], "old");
}

/// Also when the one who searched is gone by the time new mail is stored.
#[tokio::test]
async fn the_worker_itself_tells_the_sync_of_what_rules_filed() {
    let mut app = app(vec![
        page(None, vec![listed("new", "inbox", 0)]),
        page(None, vec![]),
    ])
    .await;
    assert!(app.told.try_recv().is_err());
    let start = ServerSearchCursor::default();
    search_from(&app.f, "plan", &start, 25).await.unwrap();
    assert!(matches!(app.told.try_recv(), Ok(SyncCmd::RunActions)));
    app.f._server.finish().await;
}

#[tokio::test]
async fn a_refused_sign_in_or_a_lost_connection_keeps_what_was_found_and_can_go_on() {
    let mut app = app(vec![
        page(
            Some(SECOND),
            vec![listed("a", "inbox", 200), listed("b", "old", 300)],
        ),
        Response {
            status: 401,
            body: json!({"error": {"message": "private response"}}),
        },
        // The connection ends without an answer.
        Response {
            status: 0,
            body: Value::Null,
        },
        page(None, vec![listed("c", "old", 400)]),
        page(None, vec![listed("c", "old", 400)]),
        // A new search from the start.
        page(None, vec![listed("a", "inbox", 200)]),
        page(None, vec![]),
    ])
    .await;
    let account = app.f.config.id;
    // Microsoft refuses to renew this sign-in.
    let token = app.f._server.token.clone();
    let refresh = format!("refused-{token}");
    grant(&refresh, "", None);
    let sign_in = async || {
        app.f
            .ctx
            .tokens
            .store_initial(
                account,
                token.clone(),
                Some(3600),
                Some(refresh.clone()),
                "11111111-2222-4333-8444-555555555555".into(),
                None,
            )
            .await
            .unwrap();
    };
    sign_in().await;

    let first = app.search("plan", None, 2).await;
    assert_eq!(subjects(&first), ["Subject a", "Subject b"]);
    assert_eq!(first.cursors.len(), 1);
    let failed = async || {
        let page = app.search("plan", Some(&first), 2).await;
        assert!(page.messages.is_empty() && page.cursors.is_empty());
        assert_eq!(app.listed("plan").await, ["Subject a", "Subject b"]);
        let [(id, error)] = page.failed.as_slice() else {
            panic!("{:?}", page.failed);
        };
        assert_eq!(*id, account);
        for private in ["private response", token.as_str(), "skiptoken"] {
            assert!(!error.contains(private), "{error}");
        }
        error.clone()
    };
    let refused = failed().await;
    assert!(refused.contains("re-authentication"), "{refused}");
    // The user signs in again, and the connection stops.
    sign_in().await;
    let lost = failed().await;
    assert!(lost.contains("request failed"), "{lost}");

    // **Search further** goes on from where it was.
    let page = app.search("plan", Some(&first), 2).await;
    assert_eq!(subjects(&page), ["Subject c"]);
    assert!(page.failed.is_empty() && page.cursors.is_empty());
    let found = ["Subject a", "Subject b", "Subject c"];
    assert_eq!(app.listed("plan").await, found);
    let page = app.search("plan", None, 2).await;
    assert_eq!(subjects(&page), ["Subject a"]);
    assert_eq!(app.listed("plan").await, found);

    let requests = app.f._server.finish().await;
    let further = requests
        .iter()
        .filter(|request| request.path.ends_with("$skiptoken=2"));
    assert_eq!(further.count(), 3);
}

#[tokio::test]
async fn what_the_user_types_reaches_the_server_as_text() {
    // What is typed, and the query it makes inside the outer quotes.
    let typed = [
        (
            r#""next week: (final)""#,
            r#"(\"next week final\" OR recipients:\"next week final\")"#,
        ),
        (r"from:ana\lopez:x", r#"from:\"ana lopez:x\""#),
        (
            "from:re:(plan)",
            r#"(from:\"re:\" AND (plan* OR recipients:plan*))"#,
        ),
        ("subject:Счёт from:仕事", "(subject:Счёт* AND from:仕事*)"),
        (
            r#"Déjà "OR" -to:a+b&c#d@one.example"#,
            r#"((Déjà* OR recipients:Déjà*) AND (\"OR\" OR recipients:\"OR\") AND NOT to:\"a+b&c#d@one.example\")"#,
        ),
        // A quote left open.
        (r#"subject:"Año (nuevo"#, r#"subject:\"Año nuevo\""#),
    ];
    let mut replies = Vec::from(typed.map(|_| page(None, vec![])));
    replies.push(page(None, vec![]));
    let mut app = app(replies).await;
    for (query, _) in typed {
        let page = app.search(query, None, 25).await;
        assert!(page.failed.is_empty(), "{query}: {:?}", page.failed);
    }
    let page = app
        .search("rfc822msgid:<o'neil+a@one.example>", None, 25)
        .await;
    assert!(page.failed.is_empty(), "{:?}", page.failed);

    let requests = app.f._server.finish().await;
    let expected = typed.map(|(_, query)| format!("\"{query}\""));
    assert_eq!(asked_for(&requests), expected);
    assert_eq!(
        parameter(&requests.last().unwrap().path, "$filter").unwrap(),
        "receivedDateTime ge 1900-01-01T00:00:00Z and internetMessageId eq '<o''neil+a@one.example>'"
    );
}

#[tokio::test]
async fn an_agent_search_tells_nothing_of_matches_in_hidden_folders() {
    let mut app = app(vec![
        page(
            None,
            vec![
                listed("trashed", "deleteditems", 150),
                listed("a", "inbox", 200),
                listed("hidden", "old", 300),
                listed("b", "inbox", 400),
            ],
        ),
        page(None, vec![listed("b", "inbox", 400)]),
    ])
    .await;
    let inbox = [app.f.folder_id("Inbox").await];

    let page = app.agent_search("plan", None, &inbox, 10).await;
    let found = page.messages.iter().map(|message| message.subject.as_str());
    assert_eq!(found.collect::<Vec<_>>(), ["Subject a", "Subject b"]);
    assert!(page.next.is_none());
    // Not even the store has them.
    assert!(app.f.message_id("hidden").await.is_none());
    assert!(app.f.message_id("trashed").await.is_none());
    // A search of a hidden folder is like one with no match: a next page
    // would tell that there are many.
    let page = app.agent_search("in:trash plan", None, &inbox, 10).await;
    assert!(page.messages.is_empty() && page.next.is_none());

    let requests = app.f._server.finish().await;
    assert_eq!(asked_for(&requests).len(), 2);
}

#[tokio::test]
async fn an_agent_search_goes_on_past_a_run_of_results_with_each_message_once() {
    let messages = |name: &str, first: i64| {
        (0..26)
            .map(|at| listed(&format!("{name}{at}"), "old", first + at))
            .collect::<Vec<_>>()
    };
    let (first, before) = (messages("a", 100), messages("b", 130));
    let mut app = app(vec![
        page(Some(SECOND), first.clone()),
        // The oldest message of the run came with the page before.
        page(None, vec![listed("late", "old", 90)]),
        page(None, before.clone()),
        // The next answer starts in the middle of the second run.
        page(None, before.clone()),
        page(None, before[25..].to_vec()),
    ])
    .await;
    let readable = [app.f.folder_id("Inbox").await, app.f.folder_id("Old").await];

    let mut answers = Vec::new();
    let mut last = None;
    loop {
        let page = app.agent_search("plan", last, &readable, 25).await;
        let found = page.messages.iter().map(|message| message.subject.clone());
        answers.push(found.collect::<Vec<_>>());
        if page.next.is_none() {
            break;
        }
        assert!(answers.len() < 10, "the search never ends");
        last = Some(page);
    }
    assert_eq!(
        answers.iter().map(Vec::len).collect::<Vec<_>>(),
        [25, 25, 3]
    );
    let mut found = answers.concat();
    found.sort();
    let mut expected = first
        .iter()
        .chain(&before)
        .map(|message| message["subject"].as_str().unwrap().to_owned())
        .chain(["Subject late".to_owned()])
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(found, expected);

    let requests = app.f._server.finish().await;
    let words = "(plan* OR recipients:plan*)";
    let until = |days| {
        let day = (Utc::now() - TimeDelta::days(days)).format("%Y-%m-%d");
        format!("\"{words} AND sent<={day}\"")
    };
    assert_eq!(
        asked_for(&requests),
        [format!("\"{words}\""), until(124), until(124), until(154),]
    );
}

/// What an agent does for mail that is only in the Outlook account: it
/// searches here, searches the server, and reads what that found.
#[tokio::test]
async fn an_agent_finds_and_reads_mail_that_is_only_in_the_outlook_account() {
    let raw = "From: jo@example.com\r\nTo: ana@example.com\r\nSubject: Subject b\r\n\r\nThe plan is in the old folder.";
    let mut app = app(vec![
        page(None, vec![listed("b", "old", 300)]),
        page(None, vec![listed("b", "old", 300)]),
        Response::json(json!(raw)),
    ])
    .await;
    let old = app.f.folder_id("Old").await;
    let readable = vec![app.f.folder_id("Inbox").await, old];
    let here = async || {
        let page = app
            .core
            .search_messages_in_folders("plan".into(), readable.clone(), readable.clone(), None, 20)
            .await
            .unwrap();
        let messages = page.messages.into_iter();
        messages.map(|message| message.id).collect::<Vec<_>>()
    };
    assert!(here().await.is_empty());

    let page = app.agent_search("plan", None, &readable, 10).await;
    assert_eq!(page.messages.len(), 1);
    assert!(page.next.is_none());
    let found = &page.messages[0];
    assert_eq!(found.subject, "Subject b");
    assert_eq!(app.core.agent_folder_ids(found.id).await.unwrap(), [old]);

    // The first read starts the download of the text, and a later one has it.
    let first = app.core.stored_message(found.id).await.unwrap();
    assert!(first.text_body.is_none());
    let text = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            let read = app.core.stored_message(found.id).await.unwrap();
            if read.body_state == "cached" {
                break read.text_body.unwrap();
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the text never came");
    assert!(text.contains("The plan is in the old folder."), "{text}");
    // The search of this device finds it from now on.
    assert_eq!(here().await, [found.id]);

    let requests = app.f._server.finish().await;
    assert_eq!(requests.last().unwrap().path, "/v1.0/me/messages/b/$value");
}

#[tokio::test]
async fn an_outlook_folder_hidden_between_two_pages_stays_out_of_the_next_one() {
    let results = || {
        [
            page(
                None,
                vec![
                    listed("a", "inbox", 200),
                    listed("b", "old", 300),
                    listed("c", "inbox", 400),
                ],
            ),
            page(None, vec![listed("c", "inbox", 400)]),
        ]
    };
    let mut app = app(results().into_iter().chain(results()).collect()).await;
    let inbox = app.f.folder_id("Inbox").await;
    let old = app.f.folder_id("Old").await;
    let found = |page: &AgentServerPage| {
        let messages = page.messages.iter();
        messages
            .map(|message| message.subject.clone())
            .collect::<Vec<_>>()
    };

    let first = app.agent_search("plan", None, &[inbox, old], 1).await;
    assert_eq!(found(&first), ["Subject a"]);
    // The match in Old waits for the next page when the user hides Old.
    assert!(first.next.is_some());
    assert!(app.f.message_id("b").await.is_some());
    let second = app.agent_search("plan", Some(first), &[inbox], 1).await;
    assert_eq!(found(&second), ["Subject c"]);
    assert!(second.next.is_none());
    app.f._server.finish().await;
}
