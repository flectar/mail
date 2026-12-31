//! Mail that comes in while the first listing of a large folder still runs
//! (#1721), against a stand-in that keeps a mailbox.
use super::*;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[path = "graph_inbox_tests.rs"]
mod inbox_tests;

#[path = "graph_ahead_tests.rs"]
mod ahead_tests;

const GRAPH_ORIGIN: &str = "https://graph.microsoft.com";
/// The messages in a page, of which a pass reads four.
const PAGE: usize = 5;
const HOUR: i64 = 3_600_000;

struct Stored {
    id: String,
    folder: &'static str,
    received_ms: i64,
    read: bool,
    /// The change that brought it, and the last one to it.
    created: usize,
    changed: usize,
}

/// A round of changes as it was when it began.
struct Begun {
    at: usize,
    folder: String,
    rows: Vec<String>,
}

#[derive(Default)]
struct State {
    mail: Vec<Stored>,
    /// What left a folder: the message, the folder, when it came, when it went.
    left: Vec<(String, &'static str, usize, usize)>,
    changes: usize,
    rounds: Vec<Begun>,
    /// Rounds begun before this one have expired.
    expired: usize,
    /// Pages without a change before the first one of the Inbox's listing.
    empty: usize,
    /// The Inbox's listing begins again where it should end.
    endless: bool,
    /// A listing leaves this message out.
    left_out: Option<String>,
    /// The status that a request for the newest messages gets from this place in
    /// the list on.
    refuse_newest: Option<(usize, u16)>,
    /// What a question about a message gets instead of the answer.
    bad: HashMap<String, (u16, Value)>,
    /// Pages have no more of these messages than their id.
    partial: HashSet<String>,
    /// The page sizes that requests for the Inbox's changes asked for.
    sizes: Vec<usize>,
    /// What a request for a large page of them gets.
    large_page: Option<(u16, Value)>,
    /// So many batches about messages are refused as a whole.
    bad_batches: usize,
    /// So are all batches about folders.
    no_folder_batches: bool,
    /// One that the tree's next changes bring.
    new_folder: Option<&'static str>,
    /// The status that a question about a folder's changes gets.
    refused: HashMap<String, u16>,
    /// What each request asked for, a batch for several things.
    calls: Vec<Vec<String>>,
    /// The requests that get an answer. The next gets none.
    answered_calls: Option<usize>,
    /// After so many requests of a batch the next ones meet a limit.
    limit: Option<usize>,
    /// The Inbox's pages of changes that get an answer. The next gets none.
    answered_pages: Option<usize>,
    stuck: bool,
    /// More folders than the Inbox and the Archive.
    folders: Vec<&'static str>,
    /// Folders made since the last answer about the folders.
    made: Vec<&'static str>,
    /// Folders that nobody sees.
    hidden: Vec<&'static str>,
    /// The server asks to wait.
    busy: bool,
    /// The folder of each page of changes or of a listing, in turn.
    pages: Vec<String>,
    /// How far the paused clock moves for each of them.
    page_takes: Duration,
    links: usize,
    requests: Vec<String>,
    /// Texts get no answer until a test sends one.
    hold_texts: bool,
    /// The messages whose texts wait for that.
    held: Vec<(String, tokio::net::TcpStream)>,
}

impl State {
    fn row(&self, id: &str) -> Option<Value> {
        let kept = self.mail.iter().find(|kept| kept.id == id)?;
        let received = chrono::DateTime::from_timestamp_millis(kept.received_ms).unwrap();
        let mut row = super::message(kept.folder);
        row["id"] = json!(id);
        row["subject"] = json!(id);
        row["isRead"] = json!(kept.read);
        row["flag"] = json!({"flagStatus":"notFlagged"});
        row["receivedDateTime"] = json!(received.to_rfc3339());
        row["internetMessageId"] = json!(format!("<{id}@example.com>"));
        Some(row)
    }

    /// What a page has of a message.
    fn listed(&self, id: &str) -> Value {
        if self.partial.contains(id) {
            return json!({"id":id});
        }
        self.row(id).unwrap()
    }

    /// The ids in a folder that changed after `since`, newest first.
    fn ids(&self, folder: &str, since: usize) -> Vec<String> {
        let mut kept = self
            .mail
            .iter()
            .filter(|kept| kept.folder == folder && (since == 0 || kept.changed > since))
            .collect::<Vec<_>>();
        kept.sort_by_key(|kept| std::cmp::Reverse(kept.received_ms));
        kept.into_iter().map(|kept| kept.id.clone()).collect()
    }

    fn delta(&mut self, folder: &str, query: &HashMap<String, String>) -> (u16, Value) {
        let link = |rest: String| {
            format!("{GRAPH_ORIGIN}/v1.0/me/mailFolders/{folder}/messages/delta?{rest}")
        };
        // A link names the round and how far in it, and is never the same.
        let numbers = |token: &str| {
            token
                .split('-')
                .map(|part| part.parse::<usize>().unwrap())
                .collect::<Vec<_>>()
        };
        let (round, from, empty) = if let Some(token) = query.get("$skiptoken") {
            let numbers = numbers(token);
            if numbers[0] < self.expired {
                return (410, json!({}));
            }
            (numbers[0], numbers[1], numbers[2])
        } else {
            let since = match query.get("$deltatoken") {
                Some(token) => {
                    let round = numbers(token)[0];
                    if round < self.expired {
                        return (410, json!({}));
                    }
                    Some(self.rounds[round].at)
                }
                None => None,
            };
            let mut rows = self.ids(folder, since.unwrap_or(0));
            if since.is_none() {
                rows.retain(|id| self.left_out.as_ref() != Some(id));
            }
            if let Some(since) = since {
                // What came and went in between is in no change.
                rows.extend(
                    self.left
                        .iter()
                        .filter(|(_, from, came, went)| {
                            *from == folder && *came <= since && *went > since
                        })
                        .map(|(id, ..)| format!("-{id}")),
                );
            }
            self.rounds.push(Begun {
                at: self.changes,
                folder: folder.into(),
                rows,
            });
            let empty = if since.is_none() && folder == "inbox" {
                self.empty
            } else {
                0
            };
            (self.rounds.len() - 1, 0, empty)
        };
        self.links += 1;
        let links = self.links;
        if empty > 0 {
            let next = link(format!("$skiptoken={round}-0-{}-{links}", empty - 1));
            return (200, json!({"value":[], "@odata.nextLink":next}));
        }
        let begun = &self.rounds[round];
        assert_eq!(begun.folder, folder);
        let to = (from + PAGE).min(begun.rows.len());
        let value = begun.rows[from..to]
            .iter()
            .filter_map(|id| match id.strip_prefix('-') {
                Some(id) => Some(json!({"id":id, "@removed":{"reason":"deleted"}})),
                None => self
                    .row(id)
                    .filter(|row| row["parentFolderId"] == json!(folder))
                    .map(|_| self.listed(id)),
            })
            .collect::<Vec<_>>();
        let (key, link) = if to < begun.rows.len() {
            (
                "@odata.nextLink",
                link(format!("$skiptoken={round}-{to}-0-{links}")),
            )
        } else if self.endless && folder == "inbox" {
            (
                "@odata.nextLink",
                link(format!("$skiptoken={round}-0-0-{links}")),
            )
        } else {
            ("@odata.deltaLink", link(format!("$deltatoken={round}")))
        };
        (200, json!({"value":value, key:link}))
    }

    /// A batch of requests, each answered as it would be alone.
    fn batch(&mut self, batch: &Value) -> (u16, Value) {
        let about_mail = batch["requests"][0]["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("/me/messages/"));
        if about_mail && self.bad_batches > 0 {
            self.bad_batches -= 1;
            return (400, json!({}));
        }
        if !about_mail && self.no_folder_batches {
            return (400, json!({}));
        }
        let mut answers = Vec::new();
        for (at, part) in batch["requests"].as_array().unwrap().iter().enumerate() {
            let (status, body) = if self.limit.is_some_and(|limit| at >= limit) {
                (429, json!({}))
            } else {
                self.answer(&format!("/v1.0{}", part["url"].as_str().unwrap()), 50)
            };
            answers.push(json!({"id":part["id"], "status":status, "body":body}));
        }
        (200, json!({"responses":answers}))
    }

    /// A change made here to whether a message is read.
    fn change(&mut self, path: &str, body: &Value) -> (u16, Value) {
        let id = path.strip_prefix("/v1.0/me/messages/").unwrap();
        self.changes += 1;
        let at = self.changes;
        let kept = self.mail.iter_mut().find(|kept| kept.id == id).unwrap();
        (kept.read, kept.changed) = (body["isRead"].as_bool().unwrap(), at);
        (200, json!({}))
    }

    fn answer(&mut self, path: &str, size: usize) -> (u16, Value) {
        self.requests.push(path.into());
        if self.busy {
            return (429, json!({}));
        }
        let url = reqwest::Url::parse(&format!("{GRAPH_ORIGIN}{path}")).unwrap();
        let query = url
            .query_pairs()
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect::<HashMap<_, _>>();
        let path = url.path().strip_prefix("/v1.0/me/").unwrap().to_owned();
        match path.split('/').collect::<Vec<_>>().as_slice() {
            ["mailFolders", "delta"] => {
                let folders: Vec<_> = if query.contains_key("$deltatoken") {
                    let made = self.made.drain(..).map(|name| {
                        let mut made = folder(name, name);
                        made["isHidden"] = json!(self.hidden.contains(&name));
                        made
                    });
                    let new = self.new_folder.take().into_iter();
                    made.chain(new.map(|name| folder(name, name))).collect()
                } else {
                    let more = self.folders.iter().map(|name| folder(name, name));
                    [folder("inbox", "Inbox"), folder("archive", "Archive")]
                        .into_iter()
                        .chain(more)
                        .collect()
                };
                (
                    200,
                    json!({"value":folders, "@odata.deltaLink":super::FOLDERS}),
                )
            }
            ["mailFolders", id] => (200, json!({"id":id, "unreadItemCount":0})),
            ["mailFolders", id, "messages", "delta"] if self.refused.contains_key(*id) => {
                (self.refused[*id], json!({}))
            }
            ["mailFolders", id, "messages", "delta"] => {
                self.pages.push((*id).into());
                if *id == "inbox" {
                    self.sizes.push(size);
                    if let Some(answer) = self.large_page.as_ref().filter(|_| size > 50) {
                        return answer.clone();
                    }
                }
                if *id == "inbox"
                    && let Some(left) = &mut self.answered_pages
                {
                    if *left == 0 {
                        self.stuck = true;
                        return (0, Value::Null);
                    }
                    *left -= 1;
                }
                self.delta(id, &query)
            }
            ["mailFolders", id, "messages"] => {
                assert_eq!(query["$orderby"], "receivedDateTime desc");
                let from = query
                    .get("$skip")
                    .map_or(0, |skip| skip.parse::<usize>().unwrap());
                if let Some((place, status)) = self.refuse_newest
                    && from >= place
                {
                    return (status, json!({}));
                }
                let ids = self.ids(id, 0);
                let to = (from + PAGE).min(ids.len());
                let value = ids[from..to]
                    .iter()
                    .map(|id| self.listed(id))
                    .collect::<Vec<_>>();
                let mut list = json!({"value":value});
                if to < ids.len() {
                    list["@odata.nextLink"] = json!(format!(
                        "{GRAPH_ORIGIN}/v1.0/me/mailFolders/{id}/messages?$orderby=receivedDateTime+desc&$skip={to}"
                    ));
                }
                (200, list)
            }
            ["messages", id] if self.bad.contains_key(*id) => self.bad[*id].clone(),
            ["messages", id] => match self.row(id) {
                Some(row) => (200, row),
                None => (404, json!({"error":{"code":"ErrorItemNotFound"}})),
            },
            ["messages", id, "$value"] => {
                (200, json!(format!("Subject: {id}\r\n\r\nText of {id}")))
            }
            other => panic!("{other:?}"),
        }
    }
}

/// The method, path, page size and body of a request, or None if it ended
/// before.
async fn request(stream: &mut tokio::net::TcpStream) -> Option<(String, String, usize, Value)> {
    let mut asked = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(read) => asked.extend_from_slice(&chunk[..read]),
        }
        let Some(end) = asked.windows(4).position(|part| part == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8(asked[..end].to_vec()).unwrap();
        let length = head
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
            .map_or(0, |(_, length)| length.trim().parse::<usize>().unwrap());
        let size = head
            .split_once("odata.maxpagesize=")
            .map_or(0, |(_, size)| size.lines().next().unwrap().parse().unwrap());
        let body = &asked[end + 4..];
        if body.len() < length {
            continue;
        }
        let mut line = head.split_whitespace().map(str::to_owned);
        let body = if length == 0 {
            Value::Null
        } else {
            serde_json::from_slice(body).unwrap()
        };
        return Some((line.next().unwrap(), line.next().unwrap(), size, body));
    }
}

/// The stand-in, which answers until it is dropped.
struct Server {
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    /// One whose Inbox has `count` messages, the newest an hour old, and an
    /// account that signs in there.
    async fn start(count: usize) -> (Self, Fixture<MockGraph>) {
        let state = Arc::new(Mutex::new(State::default()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let answers = Arc::clone(&state);
        let task = tokio::spawn(async move {
            let mut without_an_answer = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let Some((method, path, size, body)) = request(&mut stream).await else {
                    continue;
                };
                let ((status, body), takes) = {
                    let mut state = answers.lock().unwrap();
                    let text = path.strip_prefix("/v1.0/me/messages/");
                    if let Some(id) = text.and_then(|id| id.strip_suffix("/$value"))
                        && state.hold_texts
                    {
                        state.requests.push(path.clone());
                        state.held.push((id.to_owned(), stream));
                        continue;
                    }
                    let parts = body["requests"].as_array().into_iter().flatten();
                    let parts = parts.map(|part| part["url"].as_str().unwrap().to_owned());
                    let mut call = parts.collect::<Vec<_>>();
                    if call.is_empty() {
                        call.push(path.trim_start_matches("/v1.0").to_owned());
                    }
                    state.calls.push(call);
                    let pages = state.pages.len();
                    let answer = match method.as_str() {
                        _ if state
                            .answered_calls
                            .is_some_and(|calls| state.calls.len() > calls) =>
                        {
                            state.stuck = true;
                            (0, Value::Null)
                        }
                        "GET" => state.answer(&path, size),
                        "POST" if path == "/v1.0/$batch" => state.batch(&body),
                        "PATCH" => state.change(&path, &body),
                        _ => panic!("{method} {path}"),
                    };
                    let page = state.pages.len() > pages;
                    (answer, state.page_takes * u32::from(page))
                };
                if !takes.is_zero() {
                    tokio::time::advance(takes).await;
                }
                if status == 0 {
                    without_an_answer.push(stream);
                    continue;
                }
                let body = match body.as_str() {
                    Some(raw) => raw.to_owned(),
                    None => body.to_string(),
                };
                let length = body.len();
                let answer = format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
                );
                // The worker may be gone by now.
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        let server = Self { state, task };
        let now = now_ms();
        for n in 0..count {
            server.arrive_at(&format!("old-{n}"), now - (n as i64 + 1) * HOUR);
        }
        let f = graph_fixture(vec![]).await;
        crate::graph::test_server::route(&f._server.token, origin);
        (server, f)
    }

    fn with<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.state.lock().unwrap())
    }

    fn arrive_at(&self, id: &str, received_ms: i64) {
        self.put(id, "inbox", received_ms);
    }

    fn put(&self, id: &str, folder: &'static str, received_ms: i64) {
        self.with(|state| {
            state.changes += 1;
            state.mail.push(Stored {
                id: id.into(),
                folder,
                received_ms,
                read: false,
                created: state.changes,
                changed: state.changes,
            });
        });
    }

    /// A message comes in now.
    fn arrive(&self, id: &str) {
        self.arrive_at(id, now_ms());
    }

    /// Someone reads a message on another device.
    fn read(&self, id: &str) {
        self.with(|state| {
            state.changes += 1;
            let at = state.changes;
            let kept = state.mail.iter_mut().find(|kept| kept.id == id).unwrap();
            (kept.read, kept.changed) = (true, at);
        });
    }

    /// Someone moves a message there, or with None deletes it for good.
    fn take(&self, id: &str, to: Option<&'static str>) {
        self.with(|state| {
            state.changes += 1;
            let went = state.changes;
            let at = state.mail.iter().position(|kept| kept.id == id).unwrap();
            let mut kept = state.mail.remove(at);
            state
                .left
                .push((id.into(), kept.folder, kept.created, went));
            if let Some(to) = to {
                (kept.folder, kept.created, kept.changed) = (to, went, went);
                state.mail.push(kept);
            }
        });
    }

    /// Waits until a page of the Inbox gets no answer.
    async fn stuck(&self) {
        while !self.with(|state| state.stuck) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn requests(&self) -> usize {
        self.with(|state| state.requests.len())
    }
}

impl Fixture<MockGraph> {
    /// Passes until none is to follow at once, and returns how many.
    async fn until_the_end(&mut self) -> usize {
        for passes in 1..100 {
            if !self.pass().await.more {
                return passes;
            }
        }
        panic!("the passes never end");
    }

    async fn try_pass(&mut self) -> Result<Pass> {
        sync_mail(
            &self.ctx,
            &self.config,
            &mut self.session,
            &Scope::Everything,
            self.live_since,
            &HashSet::new(),
            &mut self.counted,
        )
        .await
    }

    /// The app starts again at once.
    fn start_again(&mut self) {
        (self.session.folders, self.session.alone) = (None, false);
        self.session.rounds.clear();
        self.session.waited = None;
        self.counted.clear();
    }

    /// The app starts again, after all the mail so far came in.
    fn restart(&mut self) {
        self.session.rounds.clear();
        self.session.waited = None;
        self.live_since = now_ms() + HOUR;
    }

    async fn has(&self, id: &str) -> bool {
        self.message_id(id).await.is_some()
    }

    async fn threads(&self, ids: &[&str]) -> Vec<i64> {
        let mut threads = Vec::new();
        for id in ids {
            threads.push(self.thread_of(self.message_id(id).await.unwrap()).await);
        }
        threads.sort_unstable();
        threads
    }

    /// Marks new mail as read that has `value` there.
    async fn add_rule(&self, field: crate::models::RuleField, value: &str) {
        use crate::models::{MailRule, RuleAction, RuleCondition, RuleOp};
        let rule = MailRule {
            id: 0,
            account_id: Some(self.config.id),
            name: value.into(),
            enabled: true,
            match_all: true,
            conditions: vec![RuleCondition {
                field,
                header: String::new(),
                op: RuleOp::Contains,
                value: value.into(),
                negate: false,
            }],
            actions: vec![RuleAction::MarkRead],
            stop: false,
        };
        let saved = self
            .ctx
            .db
            .write(move |conn| repo::rules::save(conn, &rule, now_ms()).map(drop));
        saved.await.unwrap();
    }

    fn announced_now(&mut self) -> Vec<i64> {
        let mut threads = self.announced();
        threads.sort_unstable();
        threads
    }
}

#[tokio::test]
async fn new_mail_comes_in_while_a_large_folder_is_still_listed() {
    let (server, mut f) = Server::start(70).await;
    let pass = f.pass().await;
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    assert_eq!(f.messages().await.len(), 4 * PAGE);
    assert!(f.announced().is_empty(), "old mail isn't new");

    server.arrive("first");
    let pass = f.pass().await;
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    let first = f.threads(&["first"]).await;
    assert_eq!(f.announced_now(), first);

    server.arrive("second");
    assert!(f.pass().await.more);
    let second = f.threads(&["second"]).await;
    assert_eq!(f.announced_now(), second);

    // Once the listing is through, the folder's changes name both again.
    f.until_the_end().await;
    f.until_the_end().await;
    let mut subjects = f
        .messages()
        .await
        .into_iter()
        .map(|(_, subject, ..)| subject)
        .collect::<Vec<_>>();
    subjects.sort();
    subjects.dedup();
    assert_eq!(subjects.len(), 72);
    assert_eq!(f.messages().await.len(), 72);
    assert!(f.announced().is_empty(), "announced once");

    // From here on the changes alone tell.
    let before = server.requests();
    server.arrive("third");
    assert!(!f.pass().await.more);
    let third = f.threads(&["third"]).await;
    assert_eq!(f.announced_now(), third);
    let asked = server.with(|state| state.requests[before..].join("\n"));
    assert!(!asked.contains("orderby"), "{asked}");
}

#[tokio::test]
async fn more_new_mail_than_a_page_holds_comes_in_one_pass() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    let names = (0..2 * PAGE + 2)
        .map(|n| format!("new-{n}"))
        .collect::<Vec<_>>();
    for name in &names {
        server.arrive(name);
    }
    let pass = f.pass().await;
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let threads = f.threads(&names).await;
    assert_eq!(f.announced_now(), threads);
}

#[tokio::test]
async fn what_happens_to_new_mail_elsewhere_shows_while_the_listing_runs() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    for id in ["read", "deleted", "moved", "stays"] {
        server.arrive(id);
    }
    f.pass().await;
    assert_eq!(f.announced().len(), 4);
    let moved = f.message_id("moved").await;

    server.read("read");
    server.read("old-0");
    server.take("deleted", None);
    server.take("moved", Some("archive"));
    assert!(f.pass().await.more, "the listing still runs");
    let as_it_is = async |f: &Fixture<MockGraph>| {
        let messages = f.messages().await;
        for (path, id, read) in [
            ("Inbox", "read", true),
            ("Inbox", "old-0", true),
            ("Inbox", "stays", false),
            ("Archive", "moved", false),
        ] {
            assert!(messages.contains(&kept(path, id, read, false)), "{id}");
        }
        assert!(!f.has("deleted").await);
        assert_eq!(f.message_id("moved").await, moved);
    };
    as_it_is(&f).await;

    f.until_the_end().await;
    f.until_the_end().await;
    as_it_is(&f).await;
    assert_eq!(f.messages().await.len(), 73);
    assert!(f.announced().is_empty());
}

#[tokio::test]
async fn new_mail_that_no_change_ever_names_is_asked_about() {
    let (server, mut f) = Server::start(2 * PAGE * 4).await;
    f.pass().await;
    server.arrive("short");
    // The last pages of the listing.
    let pass = f.pass().await;
    assert!(pass.more && f.has("short").await, "{pass:?}");
    server.take("short", None);
    assert_eq!(f.until_the_end().await, 1);
    assert!(!f.has("short").await);
    assert_eq!(f.messages().await.len(), 2 * PAGE * 4);
}

#[tokio::test]
async fn a_folder_listed_again_loses_only_what_is_gone() {
    let (server, mut f) = Server::start(12).await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 12);
    server.take("old-3", None);
    // It came into the folder again as the listing passed its place.
    server.with(|state| {
        state.left_out = Some("old-7".into());
        state.expired = state.rounds.len();
    });
    f.until_the_end().await;
    f.until_the_end().await;
    assert!(!f.has("old-3").await);
    assert!(f.has("old-7").await);
    assert_eq!(f.messages().await.len(), 11);
    // Each is asked about once.
    let before = server.requests();
    f.until_the_end().await;
    let asked = server.with(|state| state.requests[before..].join("\n"));
    assert!(!asked.contains("/me/messages/"), "{asked}");
    // What went that way counts for the unread mail.
    let last = |part: &str| {
        server.with(|state| state.requests.iter().rposition(|path| path.contains(part)))
    };
    assert!(last("/me/mailFolders/inbox?") > last("/me/messages/old-3"));
}

/// Only what a page has of the message is too little, and a question about it
/// gets no good answer.
#[tokio::test]
async fn a_message_the_server_does_not_give_holds_up_no_folder() {
    for bad in [(403, json!({})), (500, json!({})), (200, json!({}))] {
        let (server, mut f) = Server::start(30).await;
        let spoil = || {
            server.with(|state| {
                state.partial.insert("old-12".into());
                state.bad.insert("old-12".into(), bad.clone());
            });
        };
        spoil();
        f.until_the_end().await;
        f.until_the_end().await;
        assert!(!f.has("old-12").await && f.has("old-29").await, "{bad:?}");
        assert_eq!(f.messages().await.len(), 29, "{bad:?}");
        // Here before, it stays through another listing.
        server.with(|state| {
            state.bad.clear();
            state.expired = state.rounds.len();
        });
        f.until_the_end().await;
        f.until_the_end().await;
        assert_eq!(f.messages().await.len(), 30, "{bad:?}");
        spoil();
        server.with(|state| state.expired = state.rounds.len());
        f.until_the_end().await;
        f.until_the_end().await;
        assert!(f.has("old-12").await, "{bad:?}");
        assert_eq!(f.messages().await.len(), 30, "{bad:?}");
        // So it does when a change names it, which counts once it can be read.
        server.read("old-12");
        server.arrive("new");
        f.until_the_end().await;
        assert!(f.has("new").await, "{bad:?}");
        let old = |read| kept("Inbox", "old-12", read, false);
        assert!(f.messages().await.contains(&old(false)), "{bad:?}");
        server.with(|state| state.bad.clear());
        f.session.rounds.clear();
        f.until_the_end().await;
        assert!(f.messages().await.contains(&old(true)), "{bad:?}");
        // Whether one is gone is as little known without an answer.
        spoil();
        server.take("old-12", None);
        f.until_the_end().await;
        assert!(f.has("old-12").await, "{bad:?}");
        server.with(|state| state.bad.clear());
        f.session.rounds.clear();
        f.until_the_end().await;
        assert!(!f.has("old-12").await, "{bad:?}");
    }
}

#[tokio::test]
async fn a_listing_has_large_pages_until_one_does_not_come() {
    let (server, mut f) = Server::start(30).await;
    f.until_the_end().await;
    f.until_the_end().await;
    let sizes = server.with(|state| std::mem::take(&mut state.sizes));
    assert_eq!(sizes[..30 / PAGE], [200; 30 / PAGE]);
    assert!(sizes.len() > 30 / PAGE);
    assert!(sizes[30 / PAGE..].iter().all(|size| *size == 50));
    let much = "x".repeat(17 * 1024 * 1024);
    for answer in [(504, json!({})), (200, json!(much))] {
        let (server, mut f) = Server::start(30).await;
        server.with(|state| state.large_page = Some(answer));
        f.until_the_end().await;
        assert_eq!(f.messages().await.len(), 30);
        let sizes = server.with(|state| std::mem::take(&mut state.sizes));
        assert_eq!(sizes[..2], [200, 50]);
        assert!(sizes[2..].iter().all(|size| *size == 50), "{sizes:?}");
    }
}

#[tokio::test]
async fn a_listing_that_starts_over_waits_for_the_next_check() {
    let (server, mut f) = Server::start(3 * PAGE).await;
    server.with(|state| state.endless = true);
    assert_eq!(f.until_the_end().await, 1);
    assert_eq!(f.messages().await.len(), 3 * PAGE);
    // Each check brings the new mail nonetheless, and ends.
    for id in ["first", "second"] {
        server.arrive(id);
        let pass = f.pass().await;
        assert!(!pass.more && pass.inbox_current, "{pass:?}");
        let thread = f.threads(&[id]).await;
        assert_eq!(f.announced_now(), thread);
    }
    // It goes on where it was once the server does.
    server.with(|state| state.endless = false);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 3 * PAGE + 2);
    assert!(f.announced().is_empty());
}

#[tokio::test]
async fn pages_without_mail_end_with_the_check_as_well() {
    let (server, mut f) = Server::start(3).await;
    server.with(|state| state.empty = 1_000);
    assert_eq!(f.until_the_end().await, MOST_EMPTY / PAGES_PER_PASS);
    assert_eq!(f.until_the_end().await, MOST_EMPTY / PAGES_PER_PASS);
}

#[tokio::test]
async fn before_the_listing_brings_mail_only_what_came_since_is_new() {
    let (server, mut f) = Server::start(12).await;
    server.with(|state| state.empty = 2 * PAGES_PER_PASS);
    let pass = f.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    server.arrive("new");
    let pass = f.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    assert_eq!(f.messages().await, [kept("Inbox", "new", false, false)]);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 13);
    let new = f.threads(&["new"]).await;
    assert_eq!(f.announced_now(), new);
}

/// The account says that it checks once, not for as long as older mail comes.
#[tokio::test]
async fn an_account_is_up_to_date_while_older_mail_still_comes() {
    let (_server, f) = Server::start(100 * PAGE).await;
    // An account that isn't at rest shows each check at once.
    let account_id = f.config.id;
    let goes_offline = || set_state(&f.ctx, account_id, "offline");
    goes_offline().await;
    let mut events = f.ctx.bus.subscribe();
    let worker = Worker::start(&f).await;
    let states = async |events: &mut broadcast::Receiver<CoreEvent>, passes: usize| {
        let mut states = Vec::new();
        let mut ended = 0;
        while ended < passes {
            match events.recv().await.unwrap() {
                CoreEvent::AccountState { sync_state, .. } => states.push(sync_state),
                CoreEvent::NetworkState { online } => {
                    assert!(online);
                    ended += 1;
                }
                _ => {}
            }
        }
        states.dedup();
        states
    };
    let wait = tokio::time::timeout(A_LONG_TIME, states(&mut events, 3));
    assert_eq!(wait.await.unwrap(), ["syncing", "idle"]);
    let listing = f.ctx.db.read(move |conn| {
        let inbox = repo::ews::synced_folders(conn, account_id)?
            .into_iter()
            .find(|folder| folder.role.as_deref() == Some(roles::INBOX));
        let checked = conn.query_row(
            "SELECT caught_up_at IS NOT NULL FROM accounts WHERE id = ?1",
            [account_id],
            |row| row.get::<_, bool>(0),
        )?;
        Ok((inbox.unwrap().listing, checked))
    });
    assert_eq!(listing.await.unwrap(), (true, true));
    // A check that someone asks for shows. The end of a pass that brings older
    // mail can come before it, and then it is asked for again.
    let shown = async {
        loop {
            goes_offline().await;
            let check = SyncCmd::SyncNow { complete: None };
            worker.commands.send(check).await.unwrap();
            let next = async {
                loop {
                    if let CoreEvent::AccountState { sync_state, .. } = events.recv().await.unwrap()
                        && sync_state != "offline"
                    {
                        break sync_state;
                    }
                }
            };
            if next.await == "syncing" {
                break;
            }
        }
    };
    tokio::time::timeout(A_LONG_TIME, shown).await.unwrap();
}

/// The Inbox's newest mail is here while many changes to older mail still come,
/// so the account shows no check. Agents count on `caught_up_at`, which waits
/// for the changes.
#[tokio::test]
async fn an_account_has_caught_up_once_all_its_changes_are_here() {
    let mail = 3 * PAGES_PER_PASS * PAGE;
    let (server, mut f) = Server::start(mail).await;
    f.until_the_end().await;
    f.until_the_end().await;
    for n in 0..mail {
        server.read(&format!("old-{n}"));
    }
    // Two passes, and the third stands still.
    server.with(|state| state.answered_pages = Some(2 * PAGES_PER_PASS + 1));
    let worker = Worker::start(&f).await;
    let stuck = tokio::time::timeout(A_LONG_TIME, server.stuck());
    stuck.await.unwrap();
    let account_id = f.config.id;
    let caught_up = f
        .ctx
        .db
        .read(move |conn| Ok(repo::accounts::get(conn, account_id)?.unwrap().caught_up_at));
    assert_eq!(caught_up.await.unwrap(), None, "changes are still to come");
    drop(worker);
    server.with(|state| state.answered_pages = None);
    let pass = f.pass().await;
    assert!(!pass.more && pass.inbox_complete, "{pass:?}");
}

/// The clock stands still but for the one step.
#[tokio::test]
async fn between_passes_of_older_mail_texts_and_changes_have_their_turn() {
    let (server, f) = Server::start(100 * PAGE).await;
    let mut events = f.ctx.bus.subscribe();
    tokio::time::pause();
    let worker = at_this_moment(Worker::start(&f)).await;
    at_this_moment(a_pass(&mut events, true)).await;
    let until = async |done: fn(&State) -> bool| {
        while !server.with(|state| done(state)) {
            tokio::task::yield_now().await;
        }
    };
    let texts = |state: &State| {
        let texts = state
            .requests
            .iter()
            .filter(|path| path.contains("/$value"));
        texts.count() >= PAGES_PER_PASS * PAGE
    };
    at_this_moment(until(texts)).await;
    let pages = || server.with(|state| state.sizes.len());
    assert_eq!(pages(), PAGES_PER_PASS, "the next pass waits");
    let id = at_this_moment(f.message_id("old-0")).await.unwrap();
    at_this_moment(f.act(id, ActionKind::MarkRead, None)).await;
    worker.run_actions();
    at_this_moment(until(|state| state.mail[0].read)).await;
    assert_eq!(pages(), PAGES_PER_PASS, "the next pass waits for its time");
    // Timers end on whole milliseconds, later rather than earlier.
    let pause = OLDER_MAIL_PAUSE + Duration::from_millis(1);
    tokio::time::advance(pause).await;
    at_this_moment(a_pass(&mut events, true)).await;
    assert_eq!(pages(), 2 * PAGES_PER_PASS);
    // A check that someone asks for doesn't wait.
    let check = SyncCmd::SyncNow { complete: None };
    worker.commands.try_send(check).unwrap();
    at_this_moment(a_pass(&mut events, true)).await;
    assert_eq!(pages(), 3 * PAGES_PER_PASS);
}

/// A message that moves into the Inbox stands above mail that came in before.
#[tokio::test]
async fn a_message_moved_in_hides_no_new_mail() {
    for restarted in [false, true] {
        let (server, mut f) = Server::start(70).await;
        let now = now_ms();
        server.put("moved", "archive", now);
        f.pass().await;
        assert!(f.has("moved").await);
        server.arrive_at("new", now - 10_000);
        server.take("moved", Some("inbox"));
        if restarted {
            f.restart();
        }
        let pass = f.pass().await;
        assert!(pass.more && f.has("new").await, "{pass:?}");
        assert!(pass.inbox_current, "{pass:?}");
        let mail = f.messages().await;
        assert!(mail.contains(&kept("Inbox", "moved", false, false)));
        let new = f.threads(&["new"]).await;
        let announced = if restarted { vec![] } else { new };
        assert_eq!(f.announced_now(), announced);
    }
}

/// Mail that the listing still brings isn't new because a message from another
/// folder stands below it.
#[tokio::test]
async fn a_message_moved_in_makes_no_old_mail_new() {
    let (server, mut f) = Server::start(70).await;
    let now = now_ms();
    server.put("moved-high", "archive", now - 3 * HOUR - HOUR / 2);
    server.put("moved-low", "archive", now - 60 * HOUR - HOUR / 2);
    f.pass().await;
    f.add_rule(crate::models::RuleField::Subject, "old-").await;
    server.take("moved-high", Some("inbox"));
    server.take("moved-low", Some("inbox"));
    for restarted in [false, true] {
        if restarted {
            f.restart();
        }
        let before = f.messages().await.len();
        let pass = f.pass().await;
        assert!(pass.more && pass.inbox_current, "{pass:?}");
        // What the listing brought.
        assert_eq!(f.messages().await.len(), before + 4 * PAGE);
    }
    f.until_the_end().await;
    f.until_the_end().await;
    let mail = f.messages().await;
    assert_eq!(mail.len(), 72);
    assert!(
        mail.iter()
            .all(|(path, _, read, _)| path == "Inbox" && !read)
    );
    assert!(f.announced().is_empty());
}

/// The same before the listing brought any mail.
#[tokio::test]
async fn a_message_moved_in_first_makes_no_old_mail_new() {
    let (server, mut f) = Server::start(12).await;
    server.with(|state| state.empty = 2 * PAGES_PER_PASS);
    server.put("moved", "archive", now_ms() - 3 * HOUR - HOUR / 2);
    f.pass().await;
    server.take("moved", Some("inbox"));
    let pass = f.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    assert_eq!(f.messages().await, [kept("Inbox", "moved", false, false)]);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 13);
    assert!(f.announced().is_empty());
}

#[tokio::test]
async fn a_message_dated_ahead_hides_no_new_mail() {
    for restarted in [false, true] {
        let (server, mut f) = Server::start(70).await;
        server.arrive_at("ahead", now_ms() + 24 * HOUR);
        f.pass().await;
        f.announced();
        server.arrive("new");
        if restarted {
            f.restart();
        }
        let pass = f.pass().await;
        assert!(pass.more && pass.inbox_current, "{pass:?}");
        assert!(f.has("new").await);
    }
}

/// What came in before the app started shows ahead of the large pages of older
/// mail.
#[tokio::test]
async fn after_a_start_new_mail_comes_before_the_older_mail() {
    let (server, mut f) = Server::start(70).await;
    let now = now_ms();
    server.put("moved-high", "archive", now - 1_000);
    server.put("moved-low", "archive", now - 60 * HOUR - HOUR / 2);
    f.pass().await;
    f.add_rule(crate::models::RuleField::Subject, "old-").await;
    let names = (0..22).map(|n| format!("new-{n}")).collect::<Vec<_>>();
    for (n, name) in names.iter().enumerate() {
        server.arrive_at(name, now - 60_000 + n as i64);
    }
    server.take("moved-high", Some("inbox"));
    server.take("moved-low", Some("inbox"));
    f.restart();
    // The first large page gets no answer.
    server.with(|state| {
        state.sizes.clear();
        state.answered_pages = Some(1);
    });
    tokio::select! {
        pass = f.try_pass() => panic!("{pass:?}"),
        () = server.stuck() => {}
    }
    for name in &names {
        assert!(f.has(name).await, "{name} isn't here yet");
    }
    assert_eq!(server.with(|state| state.sizes.clone()), [50, 200]);
    let moved = kept("Inbox", "moved-high", false, false);
    assert!(f.messages().await.contains(&moved));

    server.with(|state| state.answered_pages = None);
    f.session.rounds.clear();
    f.until_the_end().await;
    f.until_the_end().await;
    let mail = f.messages().await;
    assert_eq!(mail.len(), 70 + 22 + 2);
    // No old mail went through the rules, and none is told as new.
    assert!(
        mail.iter()
            .all(|(path, _, read, _)| path == "Inbox" && !read)
    );
    assert!(f.announced().is_empty());
}

/// The same when the listing had brought no mail before the start.
#[tokio::test]
async fn after_a_start_new_mail_comes_with_the_first_older_mail() {
    let (server, mut f) = Server::start(30).await;
    server.with(|state| state.empty = 2 * PAGES_PER_PASS);
    f.pass().await;
    server.arrive("new");
    f.restart();
    let pass = f.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    assert!(f.messages().await.is_empty(), "nothing tells what is new");
    let pass = f.pass().await;
    assert!(f.has("new").await, "it isn't here yet");
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    let sizes = server.with(|state| state.sizes.clone());
    assert_eq!(sizes, [[200; 4], [50; 4], [50, 200, 200, 200]].concat());
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 31);
    assert!(f.announced().is_empty());
}

/// The same with pages that take longer than a pass has time for.
#[tokio::test]
async fn after_a_start_new_mail_comes_with_the_first_slow_page() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    server.arrive("new");
    f.restart();
    server.with(|state| {
        state.sizes.clear();
        state.page_takes = Duration::from_secs(12);
    });
    tokio::time::pause();
    let pass = at_this_moment(f.pass()).await;
    assert!(at_this_moment(f.has("new")).await, "it isn't here yet");
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    assert_eq!(server.with(|state| state.sizes.clone()), [50]);
}

/// The server dropped the state of a listing, which begins with the newest
/// mail again. So there is nothing to read ahead of it.
#[tokio::test]
async fn after_a_start_a_listing_that_begins_again_has_large_pages() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    server.arrive("new");
    f.restart();
    let before = server.with(|state| {
        state.sizes.clear();
        state.expired = state.rounds.len();
        state.requests.len()
    });
    let pass = f.pass().await;
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    assert!(f.has("new").await);
    let sizes = server.with(|state| state.sizes.clone());
    assert_eq!(sizes, [50, 200, 200, 200], "the sizes of the pages");
    let newest = server.with(|state| {
        let asked = state.requests[before..].iter();
        asked.filter(|path| path.contains("/messages?")).count()
    });
    assert_eq!(newest, 1);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 71);
}

/// The clock moves only with the pages.
#[tokio::test]
async fn slow_pages_of_older_mail_end_a_pass_sooner() {
    for (seconds, of_inbox, of_archive) in [(0, 4, 3), (2, 4, 1), (6, 2, 0), (12, 1, 0)] {
        let (server, mut f) = Server::start(100).await;
        for n in 0..3 * PAGE {
            server.put(&format!("filed-{n}"), "archive", now_ms() - HOUR);
        }
        server.with(|state| state.page_takes = Duration::from_secs(seconds));
        tokio::time::pause();
        let pass = at_this_moment(f.pass()).await;
        assert!(pass.more && pass.inbox_current, "{pass:?}");
        let pages = server.with(|state| std::mem::take(&mut state.pages));
        let mut expected = vec!["inbox"; of_inbox];
        expected.extend(vec!["archive"; of_archive]);
        assert_eq!(pages, expected, "pages of {seconds} s");

        server.arrive("new");
        let pass = at_this_moment(f.pass()).await;
        assert!(pass.more && pass.inbox_current, "{pass:?}");
        assert!(at_this_moment(f.has("new")).await);
        // Older mail goes on with the folder that waited.
        let next = if of_archive == 0 { "archive" } else { "inbox" };
        let pages = server.with(|state| state.pages[0].clone());
        assert_eq!(pages, next, "after pages of {seconds} s");
        tokio::time::resume();
    }
}

#[tokio::test]
async fn folders_with_slow_pages_take_turns() {
    let (server, mut f) = Server::start(100).await;
    server.with(|state| {
        state.folders = vec!["bills", "trips"];
        state.page_takes = Duration::from_secs(12);
    });
    for folder in ["archive", "bills", "trips"] {
        for n in 0..5 * PAGE {
            server.put(&format!("{folder}-{n}"), folder, now_ms() - HOUR);
        }
    }
    tokio::time::pause();
    for n in 0..8 {
        let name = format!("new-{n}");
        server.arrive(&name);
        let pass = at_this_moment(f.pass()).await;
        assert!(pass.more && pass.inbox_current, "{pass:?}");
        assert!(at_this_moment(f.has(&name)).await, "{name} isn't here yet");
    }
    let round = ["inbox", "archive", "bills", "trips"];
    let pages = server.with(|state| state.pages.clone());
    assert_eq!(pages, [round, round].concat(), "one page for each pass");
}

/// One that is left out of the sync is read while somebody looks at it.
#[tokio::test]
async fn an_opened_folder_waits_for_no_turn() {
    let (server, mut f) = Server::start(100).await;
    server.with(|state| {
        state.folders = vec!["bills", "trips"];
        state.page_takes = Duration::from_secs(12);
    });
    for folder in ["archive", "bills", "trips"] {
        for n in 0..5 * PAGE {
            server.put(&format!("{folder}-{n}"), folder, now_ms() - HOUR);
        }
    }
    f.config.settings.unsynced_folders.insert("trips".into());
    tokio::time::pause();
    at_this_moment(f.pass()).await;
    let account_id = f.config.id;
    let folders = f
        .ctx
        .db
        .read(move |conn| repo::ews::synced_folders(conn, account_id));
    let folders = at_this_moment(folders).await.unwrap();
    let trips = folders.iter().find(|folder| folder.path == "trips");
    let trips = trips.unwrap().id;
    let checks = HashSet::from([trips]);
    // In the last case the turn that is sure would be the opened folder's own.
    // Another one has it then.
    for (waited, expected) in [
        (None, ["archive", "trips"]),
        (None, ["bills", "trips"]),
        (Some(trips), ["trips", "archive"]),
    ] {
        server.with(|state| state.pages.clear());
        f.session.waited = waited.or(f.session.waited);
        let pass = at_this_moment(f.pass_checking(&checks)).await;
        let pages = server.with(|state| state.pages.clone());
        assert_eq!(pages, expected, "the opened folder and one more");
        assert_eq!(pass.unfinished_checks, [trips]);
    }
}

#[test]
fn a_session_begins_more_often_with_a_folder_without_mail() {
    let picked = |unbegun: &[usize]| {
        (0..8)
            .map(|random| first_to_list(unbegun, &[1, 2, 3, 4], random).unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(picked(&[3]), [3, 1, 3, 2, 3, 3, 3, 4], "3 has no mail");
    assert_eq!(picked(&[]), [1, 1, 2, 2, 3, 3, 4, 4]);
    assert_eq!(first_to_list(&[], &[], 5), None);
}

/// Nothing keeps whose turn it was, so sessions of a single pass still bring
/// all the mail.
#[tokio::test]
async fn a_restart_leaves_no_folder_with_slow_pages_out() {
    let (server, mut f) = Server::start(3 * PAGE).await;
    server.with(|state| {
        state.folders = vec!["bills", "trips"];
        state.page_takes = Duration::from_secs(12);
    });
    for folder in ["archive", "bills", "trips"] {
        for n in 0..3 * PAGE {
            server.put(&format!("{folder}-{n}"), folder, now_ms() - HOUR);
        }
    }
    tokio::time::pause();
    at_this_moment(f.pass()).await;
    f.restart();
    server.with(|state| state.pages.clear());
    at_this_moment(f.pass()).await;
    let pages = server.with(|state| state.pages.clone());
    assert_eq!(pages.len(), 2, "one page for each of two folders");
    assert!(pages[0] == "inbox" && pages[1] != "inbox", "{pages:?}");
    let mut starts = 0;
    while at_this_moment(f.messages()).await.len() < 12 * PAGE {
        starts += 1;
        assert!(starts < 200, "a folder was left out");
        f.restart();
        at_this_moment(f.pass()).await;
    }
}

/// The same once the Inbox is listed, whose changes a session reads before it
/// picks one of the others.
#[tokio::test]
async fn a_restart_picks_a_folder_behind_a_listed_inbox_too() {
    let (server, mut f) = Server::start(3).await;
    server.with(|state| state.folders = vec!["bills"]);
    for folder in ["archive", "bills"] {
        for n in 0..40 * PAGE {
            server.put(&format!("{folder}-{n}"), folder, now_ms() - HOUR);
        }
    }
    f.pass().await;
    server.with(|state| state.page_takes = Duration::from_secs(12));
    tokio::time::pause();
    let mut begun = HashSet::new();
    // Each start lists a page of one folder, so neither ends before this does.
    for start in 0..30 {
        f.restart();
        let name = format!("new-{start}");
        server.arrive(&name);
        server.with(|state| state.pages.clear());
        assert!(at_this_moment(f.pass()).await.inbox_current);
        assert!(at_this_moment(f.has(&name)).await, "{name} isn't here yet");
        let pages = server.with(|state| state.pages.clone());
        let listed = pages.iter().filter(|page| *page != "inbox");
        let listed = listed.collect::<Vec<_>>();
        assert_eq!(listed.len(), 1, "one page for one folder: {pages:?}");
        assert_eq!(pages[0], "inbox");
        begun.insert(listed[0].clone());
        if begun.len() == 2 {
            return;
        }
    }
    panic!("every start began with {begun:?}");
}

/// Changes after the listing can be about new mail, so they aren't cut short.
#[tokio::test]
async fn slow_pages_of_changes_end_no_pass_sooner() {
    let mail = (PAGES_PER_PASS + 1) * PAGE;
    let (server, mut f) = Server::start(mail).await;
    f.until_the_end().await;
    f.until_the_end().await;
    for n in 0..mail {
        server.read(&format!("old-{n}"));
    }
    server.with(|state| {
        state.sizes.clear();
        state.page_takes = Duration::from_secs(12);
    });
    tokio::time::pause();
    assert!(at_this_moment(f.pass()).await.more);
    let asked = server.with(|state| state.sizes.len());
    assert_eq!(asked, PAGES_PER_PASS, "the changes were cut short");
}

#[tokio::test]
async fn a_change_made_here_goes_out_between_passes_of_slow_pages() {
    let (server, f) = Server::start(100 * PAGE).await;
    server.with(|state| state.page_takes = Duration::from_secs(6));
    let mut events = f.ctx.bus.subscribe();
    tokio::time::pause();
    let worker = at_this_moment(Worker::start(&f)).await;
    at_this_moment(a_pass(&mut events, true)).await;
    let until = async |done: fn(&State) -> bool| {
        while !server.with(|state| done(state)) {
            tokio::task::yield_now().await;
        }
    };
    let pages = || server.with(|state| state.sizes.len());
    assert_eq!(pages(), 2, "the first pass goes by time");
    let id = at_this_moment(f.message_id("old-0")).await.unwrap();
    let pause = OLDER_MAIL_PAUSE + Duration::from_millis(1);
    // The Archive, which is empty, has the second pass.
    tokio::time::advance(pause).await;
    at_this_moment(a_pass(&mut events, true)).await;
    assert_eq!(pages(), 2);
    tokio::time::advance(pause).await;
    // The next pass has begun when the change is made.
    at_this_moment(until(|state| state.sizes.len() > 2)).await;
    at_this_moment(f.act(id, ActionKind::MarkRead, None)).await;
    worker.run_actions();
    at_this_moment(until(|state| state.mail[0].read)).await;
    assert_eq!(pages(), 4, "the change waited for more pages");
}

/// The user had it repaired, so its subject here isn't the server's.
#[tokio::test]
async fn a_repaired_message_stays_and_follows_the_server() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    let id = f.message_id("old-0").await.unwrap();
    let repair = f.ctx.db.write(move |conn| {
        conn.execute(
            "UPDATE messages SET subject = 'Repaired' WHERE id = ?1",
            [id],
        )?;
        let reading = repo::text_readings::TextReading {
            repairable: true,
            repaired: true,
            own_header: true,
        };
        repo::text_readings::note(conn, id, reading)
    });
    repair.await.unwrap();
    assert!(f.pass().await.more);
    assert_eq!(f.message_id("old-0").await, Some(id));
    let repaired = |read| kept("Inbox", "Repaired", read, false);
    assert!(f.messages().await.contains(&repaired(false)));
    // Read elsewhere, once while the listing runs and once with the changes.
    server.read("old-0");
    f.pass().await;
    assert!(f.messages().await.contains(&repaired(true)));
    f.until_the_end().await;
    f.until_the_end().await;
    server.with(|state| state.mail[0].read = false);
    server.read("old-0");
    f.until_the_end().await;
    assert_eq!(f.message_id("old-0").await, Some(id));
    assert!(f.messages().await.contains(&repaired(true)));
}

#[tokio::test]
async fn a_listing_gets_on_when_the_newest_mail_can_not_be_read() {
    for status in [400, 403, 404, 504] {
        let (server, mut f) = Server::start(50).await;
        server.with(|state| state.refuse_newest = Some((0, status)));
        f.pass().await;
        server.arrive("new");
        let pass = f.pass().await;
        assert!(pass.more && !pass.inbox_current, "{status} {pass:?}");
        // The changes after the listing have it, and are read at once.
        f.until_the_end().await;
        assert_eq!(f.messages().await.len(), 51, "{status}");
        let new = f.threads(&["new"]).await;
        assert_eq!(f.announced_now(), new);
    }
    // A limit goes for the listing too.
    let (server, mut f) = Server::start(50).await;
    f.pass().await;
    server.with(|state| state.refuse_newest = Some((0, 429)));
    let limit = f.try_pass().await;
    assert!(matches!(limit, Err(CoreError::RateLimited { .. })));
}

#[tokio::test]
async fn rules_sort_new_mail_while_the_listing_runs() {
    use crate::models::RuleField;
    let (server, mut f) = Server::start(68).await;
    let now = now_ms();
    server.arrive_at("subject-old", now - 100 * HOUR);
    server.arrive_at("text-old", now - 101 * HOUR);
    f.pass().await;
    f.add_rule(RuleField::Subject, "subject").await;
    f.add_rule(RuleField::Body, "Text of text").await;
    for id in ["subject-new", "text-new", "plain"] {
        server.arrive(id);
    }
    assert!(f.pass().await.more);
    let sorted = |mail: Vec<Kept>| {
        let read = mail.into_iter().filter(|(_, _, read, _)| *read);
        let mut read = read.map(|(_, subject, ..)| subject).collect::<Vec<_>>();
        read.sort();
        read
    };
    assert_eq!(sorted(f.messages().await), ["subject-new", "text-new"]);
    let plain = f.threads(&["plain"]).await;
    assert_eq!(f.announced_now(), plain);
    // Each is sorted once, and the older mail not at all.
    f.pass().await;
    let fetched = server.with(|state| {
        let asked = state.requests.iter();
        asked
            .filter(|path| path.ends_with("text-new/$value"))
            .count()
    });
    assert_eq!(fetched, 1);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 73);
    assert_eq!(sorted(f.messages().await), ["subject-new", "text-new"]);
    assert!(f.announced().is_empty());
}

/// What was stored when a check ended stays, and the next one goes on there.
#[tokio::test]
async fn a_check_that_ends_within_a_listing_is_gone_on_with() {
    let (server, mut f) = Server::start(70).await;
    server.with(|state| state.answered_pages = Some(2));
    tokio::select! {
        pass = f.try_pass() => panic!("{pass:?}"),
        () = server.stuck() => {}
    }
    assert_eq!(f.messages().await.len(), 2 * PAGE);
    server.with(|state| state.answered_pages = None);
    f.session.rounds.clear();
    server.arrive("new");
    let pass = f.pass().await;
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    assert_eq!(f.messages().await.len(), 6 * PAGE + 1);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 71);
    let new = f.threads(&["new"]).await;
    assert_eq!(f.announced_now(), new);
}

#[tokio::test]
async fn more_new_mail_than_a_pass_reads_comes_by_the_end() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    let count = NEWEST_PAGES * PAGE + 10;
    for n in 0..count {
        server.arrive(&format!("new-{n}"));
    }
    let pass = f.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    let mut announced = f.announced();
    assert_eq!(announced.len(), NEWEST_PAGES * PAGE);
    // The app starts again before the listing ends.
    f.session.rounds.clear();
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 70 + count);
    announced.extend(f.announced());
    announced.sort_unstable();
    announced.dedup();
    assert_eq!(announced.len(), count);
}

/// Each round asks about a hundred, in batches, and keeps what it learned when
/// a limit cuts it short.
#[tokio::test]
async fn many_messages_gone_before_a_new_listing_go_in_rounds() {
    let (server, mut f) = Server::start(RECHECKED + 30).await;
    f.until_the_end().await;
    f.until_the_end().await;
    for n in 20..RECHECKED + 30 {
        server.take(&format!("old-{n}"), None);
    }
    server.with(|state| {
        state.expired = state.rounds.len();
        state.limit = Some(3);
    });
    // The new listing takes two passes. Then the questions go out.
    assert!(f.pass().await.more);
    assert!(f.pass().await.more);
    assert_eq!(f.messages().await.len(), RECHECKED + 30);
    let limit = f.try_pass().await;
    assert!(
        matches!(limit, Err(CoreError::RateLimited { .. })),
        "{limit:?}"
    );
    assert_eq!(f.messages().await.len(), RECHECKED + 27);
    server.with(|state| state.limit = None);
    assert!(f.pass().await.more);
    assert_eq!(f.messages().await.len(), 27);
    assert!(!f.pass().await.more);
    assert_eq!(f.messages().await.len(), 20);
}

/// A fault about messages that the server is asked about: one of them alone, or
/// the whole request.
#[derive(Debug, Clone, Copy)]
enum Fault {
    Status,
    Unusable,
    Batch,
}

const FAULTS: [Fault; 3] = [Fault::Status, Fault::Unusable, Fault::Batch];

impl Fault {
    fn about(self, server: &Server, id: &str) {
        server.with(|state| {
            let bad = match self {
                Self::Status => (500, json!({})),
                // Without `isRead`.
                Self::Unusable => (200, json!({"id":id, "parentFolderId":"inbox"})),
                Self::Batch => {
                    state.bad_batches = 1;
                    return;
                }
            };
            state.bad.insert(id.into(), bad);
        });
    }
}

#[tokio::test]
async fn a_message_without_a_good_answer_holds_up_no_other() {
    for fault in FAULTS {
        let (server, mut f) = Server::start(40).await;
        f.until_the_end().await;
        f.until_the_end().await;
        for n in 10..40 {
            server.take(&format!("old-{n}"), None);
        }
        server.with(|state| state.expired = state.rounds.len());
        assert!(f.pass().await.more, "{fault:?}");
        // The questions, of which the first ones go wrong. Then the next
        // folder is read.
        fault.about(&server, "old-10");
        server.put("filed", "archive", now_ms());
        assert!(!f.pass().await.more, "{fault:?}");
        assert!(f.has("filed").await && f.has("old-10").await, "{fault:?}");
        let stay = if matches!(fault, Fault::Batch) { 20 } else { 1 };
        assert_eq!(f.messages().await.len(), 11 + stay, "{fault:?}");
        // The question comes again once the account connects anew.
        server.with(|state| state.bad.clear());
        f.pass().await;
        assert_eq!(f.messages().await.len(), 11 + stay, "{fault:?}");
        f.session.rounds.clear();
        f.until_the_end().await;
        assert_eq!(f.messages().await.len(), 11, "{fault:?}");
    }
}

#[tokio::test]
async fn new_mail_without_a_good_answer_holds_up_no_listing() {
    for fault in FAULTS {
        let (server, mut f) = Server::start(70).await;
        f.pass().await;
        for id in ["one", "two", "three"] {
            server.arrive(id);
        }
        f.pass().await;
        for id in ["one", "two", "three"] {
            server.take(id, None);
        }
        fault.about(&server, "one");
        let pass = f.pass().await;
        assert!(pass.more && pass.inbox_current, "{fault:?} {pass:?}");
        assert!(f.has("one").await, "{fault:?}");
        let stay = if matches!(fault, Fault::Batch) { 3 } else { 1 };
        assert_eq!(f.messages().await.len(), 12 * PAGE + stay, "{fault:?}");
        server.with(|state| state.bad.clear());
        f.until_the_end().await;
        f.until_the_end().await;
        assert_eq!(f.messages().await.len(), 70, "{fault:?}");
    }
}

/// Those without a good answer have the lowest ids, so they come first.
#[tokio::test]
async fn many_messages_without_a_good_answer_hold_up_none_behind_them() {
    for bad in [21, RECHECKED] {
        let (server, mut f) = Server::start(RECHECKED + 40).await;
        f.until_the_end().await;
        f.until_the_end().await;
        for n in 10..RECHECKED + 40 {
            server.take(&format!("old-{n}"), None);
        }
        for n in 10..10 + bad {
            Fault::Status.about(&server, &format!("old-{n}"));
        }
        server.with(|state| state.expired = state.rounds.len());
        assert!(f.pass().await.more);
        // A pass that learned nothing doesn't start the next one.
        assert_eq!(f.pass().await.more, bad < RECHECKED);
        assert_eq!(f.messages().await.len(), 40 + bad);
        assert!(!f.pass().await.more);
        assert_eq!(f.messages().await.len(), 10 + bad);
    }
}

#[tokio::test]
async fn new_mail_read_before_a_fault_is_kept() {
    let (server, mut f) = Server::start(70).await;
    f.pass().await;
    for n in 0..PAGE + 3 {
        server.arrive(&format!("new-{n}"));
    }
    server.with(|state| state.refuse_newest = Some((PAGE, 504)));
    let pass = f.pass().await;
    assert!(pass.more && !pass.inbox_current, "{pass:?}");
    assert_eq!(f.announced().len(), PAGE);
    server.with(|state| state.refuse_newest = None);
    let pass = f.pass().await;
    assert!(pass.more && pass.inbox_current, "{pass:?}");
    assert_eq!(f.announced().len(), 3);
}

/// The reading ends with a page whose last message the folder's listing named,
/// not one that moved in.
#[tokio::test]
async fn a_message_moved_in_ends_no_reading() {
    for later in [false, true] {
        let (server, mut f) = Server::start(70).await;
        let now = now_ms();
        server.put("moved", "archive", now - 10_000);
        f.pass().await;
        for n in 0..PAGE - 1 {
            server.arrive_at(&format!("new-{n}"), now);
        }
        server.take("moved", Some("inbox"));
        if later {
            assert!(f.pass().await.inbox_current);
        }
        server.arrive_at("below", now - 20_000);
        let pass = f.pass().await;
        assert!(pass.more && pass.inbox_current, "{pass:?}");
        assert!(f.has("below").await, "{later}");
    }
}

/// The listing starts over while the server is asked about mail. The answers
/// then count for nothing, and all of it waits for the new listing.
#[tokio::test]
async fn a_listing_that_starts_over_goes_before_the_questions() {
    let (server, mut f) = Server::start(6).await;
    f.until_the_end().await;
    f.until_the_end().await;
    let account_id = f.config.id;
    let folders = f
        .ctx
        .db
        .read(move |conn| repo::ews::synced_folders(conn, account_id))
        .await
        .unwrap();
    let mut folders = folders.into_iter();
    let before = folders
        .find(|folder| folder.role.as_deref() == Some(roles::INBOX))
        .unwrap();
    let folder_id = before.id;
    let list_again = f
        .ctx
        .db
        .write(move |conn| repo::ews::list_again(conn, folder_id));
    list_again.await.unwrap();
    server.take("old-3", None);
    let place = (before.id, before.role.clone());
    let places = super::super::super::Places {
        folders: HashMap::from([(before.ews_id.clone(), place)]),
        partial: false,
    };
    let client = &f.session.client;
    let super::super::super::Mailbox::Graph(graph) = client else {
        panic!("a Graph account");
    };
    let (ctx, config, since) = (&f.ctx, &f.config, f.live_since);
    let mut round = Round::default();
    let mut read = FolderRead::default();
    let asked = settle(
        ctx, config, client, graph, &places, &before, &mut round, &mut read, true, None, since,
    );
    asked.await.unwrap();
    assert!(read.more && !read.changed && !round.settled);
    server.arrive("new");
    let newest = read_newest(
        ctx, config, client, graph, &places, &before, None, None, since,
    );
    assert!(!newest.await.unwrap());
    let waiting = f
        .ctx
        .db
        .read(move |conn| repo::ews::unlisted(conn, folder_id, 0, None, RECHECKED));
    assert_eq!(waiting.await.unwrap().len(), 6);
    assert!(!f.has("new").await);
    f.until_the_end().await;
    f.until_the_end().await;
    assert_eq!(f.messages().await.len(), 6);
    assert!(f.has("new").await && !f.has("old-3").await);
}

const FOLDERS_BESIDE: [&str; 18] = [
    "f-01", "f-02", "f-03", "f-04", "f-05", "f-06", "f-07", "f-08", "f-09", "f-10", "f-11", "f-12",
    "f-13", "f-14", "f-15", "f-16", "f-17", "f-18",
];

/// An account with twenty folders whose mail is all here.
async fn with_twenty_folders() -> (Server, Fixture<MockGraph>) {
    let (server, mut f) = Server::start(3).await;
    server.with(|state| state.folders = FOLDERS_BESIDE.to_vec());
    f.until_the_end().await;
    f.until_the_end().await;
    server.with(|state| state.calls.clear());
    (server, f)
}

/// New mail waits for one answer, not for those about the folders.
#[tokio::test]
async fn new_mail_comes_with_the_first_answer() {
    for start in [true, false] {
        let (server, mut f) = with_twenty_folders().await;
        if start {
            f.start_again();
        }
        server.arrive("new");
        server.with(|state| state.answered_calls = Some(1));
        tokio::select! {
            pass = f.try_pass() => panic!("{pass:?}"),
            () = server.stuck() => {}
        }
        assert!(f.has("new").await, "{start}");
        let new = f.threads(&["new"]).await;
        assert_eq!(f.announced_now(), new);
    }
}

#[tokio::test]
async fn twenty_folders_take_few_requests() {
    let (server, mut f) = with_twenty_folders().await;
    // The Inbox, the ids by name, the tree, the other folders, the counts.
    for (start, sizes) in [(true, vec![1, 8, 1, 19, 20]), (false, vec![1, 1, 19, 1])] {
        if start {
            f.start_again();
        }
        server.arrive(if start { "one" } else { "two" });
        let pass = f.pass().await;
        assert!(!pass.more && pass.inbox_complete, "{pass:?}");
        let calls = server.with(|state| std::mem::take(&mut state.calls));
        let asked = calls.iter().map(Vec::len).collect::<Vec<_>>();
        assert_eq!(asked, sizes, "{calls:?}");
        assert!(calls[0][0].contains("/inbox/messages/delta"), "{calls:?}");
    }
}

/// Where the changes of each folder go on from.
async fn states(f: &Fixture<MockGraph>) -> HashMap<String, Option<String>> {
    let (folders, _) = stored_folders(&f.ctx, f.config.id, false).await.unwrap();
    let states = folders.into_iter().map(|it| (it.ews_id, it.item_state));
    states.collect()
}

/// The server's links are never the same, so each check keeps those of every
/// folder, also without news.
#[tokio::test]
async fn folders_without_news_go_on_from_their_last_answers() {
    let (server, mut f) = with_twenty_folders().await;
    let before = states(&f).await;
    let pass = f.pass().await;
    assert!(!pass.more && pass.inbox_complete, "{pass:?}");
    let after = states(&f).await;
    assert_eq!(after.len(), before.len());
    for (id, state) in &after {
        assert_ne!(before[id], *state, "{id}");
    }
    server.put("late", "f-18", now_ms());
    f.pass().await;
    assert!(f.has("late").await);
}

/// A listing that started over while the server was asked keeps its place.
#[tokio::test]
async fn a_folder_listed_anew_meanwhile_keeps_no_old_state() {
    let (_server, f) = with_twenty_folders().await;
    let (folders, _) = stored_folders(&f.ctx, f.config.id, false).await.unwrap();
    let (quiet, listed) = (folders[2].clone(), folders[3].clone());
    begin_listing(&f.ctx, &mut listed.clone(), None)
        .await
        .unwrap();
    let state = "the next".to_owned();
    let answers = vec![
        (quiet.clone(), state.clone()),
        (listed.clone(), state.clone()),
    ];
    assert_eq!(keep_states(&f.ctx, answers).await.unwrap(), [quiet.id]);
    let after = states(&f).await;
    assert_eq!(after[&quiet.ews_id], Some(state));
    assert_eq!(after[&listed.ews_id], None);
}

/// A folder that is refused, gone, or meets a limit keeps no other from its
/// mail. The check fails over a refusal and a limit as it does over a folder
/// that is asked about alone.
#[tokio::test]
async fn a_folder_with_a_problem_holds_up_no_other() {
    for (status, fails) in [(403, true), (500, true), (404, false), (429, true)] {
        let (server, mut f) = with_twenty_folders().await;
        server.with(|state| state.refused.insert("f-02".into(), status));
        server.arrive("new");
        server.put("early", "f-01", now_ms());
        server.put("hidden", "f-02", now_ms());
        server.put("late", "f-18", now_ms());
        let pass = f.try_pass().await;
        assert_eq!(pass.is_err(), fails, "{status} {pass:?}");
        assert_eq!(
            matches!(pass, Err(CoreError::RateLimited { .. })),
            status == 429,
            "{pass:?}"
        );
        for id in ["new", "early", "late"] {
            assert!(f.has(id).await, "{status} {id}");
        }
        assert!(!f.has("hidden").await, "{status}");
        server.with(|state| state.refused.clear());
        f.pass().await;
        assert!(f.has("hidden").await, "{status}");
    }
}

/// Something on the way may take no batches. Then each folder is asked about
/// alone, and no batch is tried again.
#[tokio::test]
async fn folders_come_without_batches_too() {
    let (server, mut f) = with_twenty_folders().await;
    f.start_again();
    server.with(|state| state.no_folder_batches = true);
    for id in ["one", "two"] {
        server.put(id, "f-18", now_ms());
        f.pass().await;
        assert!(f.has(id).await);
    }
    let calls = server.with(|state| std::mem::take(&mut state.calls));
    let changes = calls.iter().filter(|call| {
        call.len() > 1 && call.iter().all(|asked| asked.contains("/messages/delta"))
    });
    assert_eq!(changes.count(), 1, "{calls:?}");
}

/// A message that moved out of the Inbox to a folder made meanwhile keeps what
/// is here of it, though the Inbox comes before the folders.
#[tokio::test]
async fn a_message_moved_to_a_new_folder_stays_the_same() {
    let (server, mut f) = with_twenty_folders().await;
    let id = f.message_id("old-1").await.unwrap();
    server.with(|state| state.new_folder = Some("Trips"));
    server.take("old-1", Some("Trips"));
    server.arrive("new");
    f.pass().await;
    assert!(f.has("new").await);
    assert_eq!(f.message_id("old-1").await, Some(id));
    let moved = kept("Trips", "old-1", false, false);
    assert!(f.messages().await.contains(&moved));
}
