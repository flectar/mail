//! Local JMAP, IMAP and POP3 servers with fictional mail, and an app that the
//! user starts and quits, for the tests of older mail (tests/older_mail.rs).
//! A test can hold back one answer of a server, to change a setting or to quit
//! the app at an exact point of a download.

use flectar_mail_core::Core;
use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
use flectar_mail_core::config::Paths;
use flectar_mail_core::models::*;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

/// Time enough for a slow computer. No timed check hides a fault in it, as the
/// accounts check only when asked ([`add_account`]). The workers for the older
/// mail and the texts of IMAP do look once a minute.
pub const DEADLINE: Duration = Duration::from_secs(120);

/// One message on a server. It is unread.
#[derive(Clone)]
pub struct Mail {
    pub folder: &'static str,
    /// The UID in its folder.
    pub uid: usize,
    pub subject: String,
    date: chrono::DateTime<chrono::Utc>,
}

impl Mail {
    fn header(&self) -> String {
        format!(
            "Message-ID: <{}@older.example>\r\nFrom: Ana Ruiz <ana@older.example>\r\n\
             To: reader@older.example\r\nSubject: {}\r\nDate: {}\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n",
            self.subject,
            self.subject,
            self.date.to_rfc2822()
        )
    }

    fn text(&self) -> String {
        format!("About {}.\r\n", self.subject)
    }
}

type Matcher = Box<dyn Fn(&str) -> bool + Send + Sync>;

struct HeldRequest {
    matches: Matcher,
    reached: watch::Sender<Option<String>>,
    released: watch::Sender<bool>,
}

/// An answer that the server holds back until the test releases it. A hold
/// that the test does not release stays until the test ends, also when the
/// app quits.
pub struct Hold(Arc<HeldRequest>);

impl Hold {
    /// Waits for the request, and gives its line in the log of the server.
    pub async fn reached(&self) -> String {
        let mut reached = self.0.reached.subscribe();
        tokio::time::timeout(DEADLINE, reached.wait_for(Option::is_some))
            .await
            .expect("the request to hold back never came")
            .unwrap()
            .clone()
            .unwrap()
    }

    pub fn release(self) {
        self.0.released.send_replace(true);
    }
}

/// What the servers have in common: the mail, a log, and the held answers.
#[derive(Clone, Default)]
pub struct Server {
    pub port: u16,
    folders: Vec<&'static str>,
    mail: Arc<Mutex<Vec<Mail>>>,
    log: Arc<Mutex<Vec<String>>>,
    holds: Arc<Mutex<Vec<Arc<HeldRequest>>>>,
}

impl Server {
    async fn bind(folders: &[&'static str]) -> (Self, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            folders: folders.to_vec(),
            ..Self::default()
        };
        (server, listener)
    }

    pub fn receive(&self, folder: &'static str, subject: &str, days_old: i64) {
        assert!(self.folders.contains(&folder));
        let mut mail = self.mail.lock().unwrap();
        let uid = mail.iter().filter(|m| m.folder == folder).count() + 1;
        mail.push(Mail {
            folder,
            uid,
            subject: subject.into(),
            date: chrono::Utc::now() - chrono::Duration::days(days_old),
        });
    }

    pub fn mail(&self) -> Vec<Mail> {
        self.mail.lock().unwrap().clone()
    }

    fn mail_in(&self, folder: &str) -> Vec<Mail> {
        let mut mail = self.mail();
        mail.retain(|m| m.folder == folder);
        mail
    }

    /// The subjects of all the mail, in order.
    pub fn subjects(&self) -> Vec<String> {
        let mut subjects: Vec<_> = self.mail().into_iter().map(|m| m.subject).collect();
        subjects.sort();
        subjects
    }

    /// The requests, each with the number of its connection first.
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    pub fn forget_log(&self) {
        self.log.lock().unwrap().clear();
    }

    /// Holds back the answer to the next request whose line in the log
    /// `matches` accepts.
    pub fn hold(&self, matches: impl Fn(&str) -> bool + Send + Sync + 'static) -> Hold {
        let held = Arc::new(HeldRequest {
            matches: Box::new(matches),
            reached: watch::Sender::new(None),
            released: watch::Sender::new(false),
        });
        self.holds.lock().unwrap().push(held.clone());
        Hold(held)
    }

    /// Logs a request, and waits while the test holds back its answer.
    async fn request(&self, line: String) {
        self.log.lock().unwrap().push(line.clone());
        let held = {
            let mut holds = self.holds.lock().unwrap();
            let found = holds.iter().position(|held| (held.matches)(&line));
            found.map(|index| holds.remove(index))
        };
        if let Some(held) = held {
            held.reached.send_replace(Some(line));
            let _ = held
                .released
                .subscribe()
                .wait_for(|released| *released)
                .await;
        }
    }
}

/// Starts a JMAP server. Its Email state is the number of its messages.
pub async fn jmap_server(folders: &[&'static str]) -> Server {
    let (server, listener) = Server::bind(folders).await;
    let serving = server.clone();
    tokio::spawn(async move {
        let mut connection = 0;
        while let Ok((stream, _)) = listener.accept().await {
            connection += 1;
            let server = serving.clone();
            tokio::spawn(async move {
                let _ = serve_jmap(server, stream, connection).await;
            });
        }
    });
    server
}

/// The most messages that one Email/get of the JMAP server gives.
const JMAP_PAGE: usize = 2;

fn jmap_session(port: u16) -> Value {
    let origin = format!("http://127.0.0.1:{port}");
    let core = json!({
        "maxSizeUpload": 50_000_000, "maxConcurrentUpload": 4,
        "maxSizeRequest": 10_000_000, "maxConcurrentRequests": 4,
        "maxCallsInRequest": 16, "maxObjectsInGet": JMAP_PAGE,
        "maxObjectsInSet": 500, "collationAlgorithms": []
    });
    let mail = json!({
        "maxMailboxesPerEmail": null, "maxMailboxDepth": 10,
        "maxSizeMailboxName": 255, "maxSizeAttachmentsPerEmail": 50_000_000,
        "emailQuerySortOptions": ["receivedAt"], "mayCreateTopLevelMailbox": true
    });
    let submission = json!({"maxDelayedSend": 0, "submissionExtensions": {}});
    json!({
        "capabilities": {
            "urn:ietf:params:jmap:core": core,
            "urn:ietf:params:jmap:mail": mail,
            "urn:ietf:params:jmap:submission": submission
        },
        "accounts": {"mail-account": {
            "name": "Reader", "isPersonal": true, "isReadOnly": false,
            "accountCapabilities": {
                "urn:ietf:params:jmap:mail": mail,
                "urn:ietf:params:jmap:submission": submission
            }
        }},
        "primaryAccounts": {"urn:ietf:params:jmap:mail": "mail-account"},
        "username": "reader@older.example", "apiUrl": format!("{origin}/api"),
        "downloadUrl": format!("{origin}/download/{{accountId}}/{{blobId}}/{{name}}?accept={{type}}"),
        "uploadUrl": format!("{origin}/upload/{{accountId}}"),
        "eventSourceUrl": format!("{origin}/events?types={{types}}&closeafter={{closeafter}}&ping={{ping}}"),
        "state": "session-0"
    })
}

async fn serve_jmap(server: Server, stream: TcpStream, connection: usize) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let mut start = String::new();
        if stream.read_line(&mut start).await? == 0 {
            return Ok(());
        }
        let mut length = 0;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await? == 0 {
                return Ok(());
            }
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; length];
        stream.read_exact(&mut body).await?;
        // Without an event source, the app checks at its interval.
        let (status, answer) = if start.starts_with("GET /events") {
            ("404 Not Found", json!({"status": 404}))
        } else if start.starts_with("GET ") {
            ("200 OK", jmap_session(server.port))
        } else {
            let request: Value = serde_json::from_slice(&body).unwrap();
            let mut responses: Vec<Value> = Vec::new();
            for call in request["methodCalls"].as_array().unwrap() {
                let method = call[0].as_str().unwrap();
                let args = with_ids(&call[1], &responses);
                server
                    .request(format!("{connection} {method} {args}"))
                    .await;
                responses.push(json!([method, server.jmap_answer(method, &args), call[2]]));
            }
            let answer = json!({"methodResponses": responses, "sessionState": "session-0"});
            ("200 OK", answer)
        };
        let answer = answer.to_string();
        let http = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}",
            answer.len()
        );
        stream.write_all(http.as_bytes()).await?;
    }
}

/// The arguments of a call, with the ids that it takes from the answer to an
/// earlier call of its request (RFC 8620 section 3.7).
fn with_ids(args: &Value, answered: &[Value]) -> Value {
    let mut args = args.clone();
    if let Some(from) = args.as_object_mut().unwrap().remove("#ids") {
        let mut answers = answered.iter();
        let answer = answers.find(|answer| answer[2] == from["resultOf"]);
        let ids = answer.unwrap()[1].pointer(from["path"].as_str().unwrap());
        args["ids"] = ids.unwrap().clone();
    }
    args
}

impl Server {
    /// The id of a message, which its subject gives.
    fn jmap_emails(&self) -> Vec<Value> {
        self.mail()
            .iter()
            .map(|mail| {
                let part = json!([{
                    "partId": "1", "blobId": format!("part-{}", mail.subject),
                    "size": mail.text().len(), "type": "text/plain"
                }]);
                json!({
                    "id": mail.subject, "blobId": format!("blob-{}", mail.subject),
                    "threadId": format!("thread-{}", mail.subject),
                    "mailboxIds": {mail.folder: true}, "keywords": {},
                    "size": 400,
                    "receivedAt": mail.date.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                    "messageId": [format!("{}@older.example", mail.subject)],
                    "from": [{"name": "Ana Ruiz", "email": "ana@older.example"}],
                    "to": [{"name": "Reader", "email": "reader@older.example"}],
                    "subject": mail.subject, "hasAttachment": false, "attachments": [],
                    "preview": mail.text(), "textBody": part, "htmlBody": part,
                    "bodyValues": {"1": {
                        "value": mail.text(), "isEncodingProblem": false, "isTruncated": false
                    }}
                })
            })
            .collect()
    }

    fn jmap_answer(&self, method: &str, args: &Value) -> Value {
        let emails = self.jmap_emails();
        let state = format!("{}", emails.len());
        match method {
            "Mailbox/get" => {
                let list = self
                    .folders
                    .iter()
                    .filter(|name| {
                        args["ids"]
                            .as_array()
                            .is_none_or(|ids| ids.contains(&json!(name)))
                    })
                    .map(|name| {
                        let role = (*name == "Inbox").then_some("inbox");
                        let unread = self.mail_in(name).len();
                        json!({"id": name, "name": name, "role": role, "unreadEmails": unread})
                    })
                    .collect::<Vec<_>>();
                json!({"accountId": "mail-account", "state": state, "list": list, "notFound": []})
            }
            "Mailbox/query" => json!({
                "accountId": "mail-account", "queryState": "mailboxes",
                "canCalculateChanges": false, "position": args["position"].as_u64().unwrap_or(0),
                "total": self.folders.len(),
                "ids": self.folders.iter()
                    .skip(args["position"].as_u64().unwrap_or(0) as usize).collect::<Vec<_>>()
            }),
            "Mailbox/changes" => json!({
                "accountId": "mail-account", "oldState": args["sinceState"], "newState": state,
                "hasMoreChanges": false, "created": [], "updated": self.folders, "destroyed": [],
                "updatedProperties": null
            }),
            "Email/changes" => {
                let since: usize = args["sinceState"].as_str().unwrap().parse().unwrap();
                let most = args["maxChanges"]
                    .as_u64()
                    .map_or(usize::MAX, |most| most as usize);
                let until = emails.len().min(since.saturating_add(most));
                let created: Vec<_> = emails[since..until]
                    .iter()
                    .map(|email| &email["id"])
                    .collect();
                json!({
                    "accountId": "mail-account", "oldState": args["sinceState"],
                    "newState": until.to_string(), "hasMoreChanges": until < emails.len(),
                    "created": created, "updated": [], "destroyed": []
                })
            }
            "Email/query" => {
                // One condition, or the conditions of an AND.
                let conditions = match args["filter"].get("conditions") {
                    Some(conditions) => conditions.as_array().unwrap().clone(),
                    None => vec![args["filter"].clone()],
                };
                let received = |value: &Value| {
                    chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap()).unwrap()
                };
                let mut found = emails;
                for (name, value) in conditions.iter().filter_map(Value::as_object).flatten() {
                    found.retain(|email| {
                        let folder = email["mailboxIds"].as_object().unwrap().keys().next();
                        match name.as_str() {
                            "after" => received(&email["receivedAt"]) >= received(value),
                            "inMailbox" => *value == json!(folder),
                            "inMailboxOtherThan" => {
                                !value.as_array().unwrap().contains(&json!(folder))
                            }
                            other => panic!("unexpected filter {other}"),
                        }
                    });
                }
                found.sort_by_key(|email| std::cmp::Reverse(received(&email["receivedAt"])));
                let position = args["position"].as_u64().unwrap_or(0) as usize;
                json!({
                    "accountId": "mail-account", "queryState": state,
                    "canCalculateChanges": false, "position": position, "total": found.len(),
                    "ids": found.iter().skip(position).map(|email| &email["id"]).collect::<Vec<_>>()
                })
            }
            "Email/get" => {
                let ids = args["ids"].as_array().unwrap();
                assert!(
                    ids.len() <= JMAP_PAGE,
                    "the server allows {JMAP_PAGE} messages"
                );
                let (list, _): (Vec<_>, Vec<_>) = emails
                    .into_iter()
                    .partition(|email| ids.contains(&email["id"]));
                json!({"accountId": "mail-account", "state": state, "list": list, "notFound": []})
            }
            "Identity/get" => json!({
                "accountId": "mail-account", "state": "identities", "notFound": [],
                "list": [{"id": "reader", "name": "Reader", "email": "reader@older.example"}]
            }),
            other => panic!("unexpected method {other}"),
        }
    }

    /// The messages whose `property` the app asked the JMAP server for, in
    /// order.
    pub fn jmap_fetched(&self, property: &str) -> Vec<String> {
        let mut fetched = Vec::new();
        for line in self.log() {
            if let Some((_, args)) = line.split_once(" Email/get ") {
                let args: Value = serde_json::from_str(args).unwrap();
                if args["properties"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(property))
                {
                    let ids = args["ids"].as_array().unwrap();
                    fetched.extend(ids.iter().map(|id| id.as_str().unwrap().to_owned()));
                }
            }
        }
        fetched.sort();
        fetched
    }
}

/// Starts an IMAP server without encryption and without IDLE.
pub async fn imap_server(folders: &[&'static str]) -> Server {
    let (server, listener) = Server::bind(folders).await;
    let serving = server.clone();
    tokio::spawn(async move {
        let mut connection = 0;
        while let Ok((stream, _)) = listener.accept().await {
            connection += 1;
            let server = serving.clone();
            tokio::spawn(async move {
                let _ = serve_imap(server, stream, connection).await;
            });
        }
    });
    server
}

async fn serve_imap(server: Server, stream: TcpStream, connection: usize) -> std::io::Result<()> {
    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    write
        .write_all(b"* OK [CAPABILITY IMAP4rev1 UIDPLUS] Stub ready\r\n")
        .await?;
    let mut selected = String::new();
    while let Some(command) = read_imap_command(&mut read, &mut write).await? {
        let (tag, rest) = command.split_once(' ').unwrap_or((&command, ""));
        server
            .request(format!("{connection} {selected} {rest}"))
            .await;
        let (verb, arguments) = rest.split_once(' ').unwrap_or((rest, ""));
        let ok = format!("{tag} OK done\r\n");
        let reply = match verb.to_ascii_uppercase().as_str() {
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 UIDPLUS\r\n{ok}"),
            verb @ ("LIST" | "LSUB") => {
                let names = server.folders.iter();
                names
                    .map(|name| format!("* {verb} (\\HasNoChildren) \"/\" \"{name}\"\r\n"))
                    .collect::<String>()
                    + &ok
            }
            "NAMESPACE" => format!("* NAMESPACE ((\"\" \"/\")) NIL NIL\r\n{ok}"),
            "SELECT" | "EXAMINE" => {
                selected = arguments.trim_matches('"').to_owned();
                let count = server.mail_in(&selected).len();
                format!(
                    "* FLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft)\r\n\
                     * {count} EXISTS\r\n* 0 RECENT\r\n* OK [UIDVALIDITY 7] ok\r\n\
                     * OK [UIDNEXT {}] ok\r\n{tag} OK [READ-WRITE] done\r\n",
                    count + 1
                )
            }
            "STATUS" => {
                let name = arguments.split_once(" (").unwrap().0.trim_matches('"');
                let count = server.mail_in(name).len();
                format!(
                    "* STATUS \"{name}\" (MESSAGES {count} UIDNEXT {} UNSEEN {count} \
                     UIDVALIDITY 7)\r\n{ok}",
                    count + 1
                )
            }
            "UID" => {
                let (what, arguments) = arguments.split_once(' ').unwrap();
                let mail = server.mail_in(&selected);
                match what {
                    "SEARCH" => imap_search(&mail, arguments) + &ok,
                    "FETCH" => imap_fetch(&mail, arguments) + &ok,
                    _ => ok,
                }
            }
            "LOGOUT" => {
                write
                    .write_all(format!("* BYE bye\r\n{ok}").as_bytes())
                    .await?;
                return Ok(());
            }
            "LOGIN" | "NOOP" | "CHECK" | "CLOSE" | "UNSELECT" | "ENABLE" | "ID" => ok,
            _ => format!("{tag} BAD unknown command\r\n"),
        };
        write.write_all(reply.as_bytes()).await?;
    }
    Ok(())
}

/// The next command, with its literals read in.
async fn read_imap_command(
    read: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    write: &mut tokio::net::tcp::OwnedWriteHalf,
) -> std::io::Result<Option<String>> {
    let mut command = String::new();
    loop {
        let mut line = String::new();
        if read.read_line(&mut line).await? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        let literal = line
            .strip_suffix('}')
            .and_then(|start| start.rsplit_once('{'))
            .and_then(|(before, size)| Some((before, size.parse::<usize>().ok()?)));
        let Some((before, size)) = literal else {
            command.push_str(line);
            return Ok(Some(command));
        };
        write.write_all(b"+ go ahead\r\n").await?;
        let mut bytes = vec![0; size];
        read.read_exact(&mut bytes).await?;
        command.push_str(&format!("{before}\"{}\"", String::from_utf8_lossy(&bytes)));
    }
}

/// If `uid` is in an IMAP sequence set such as `1:3,7` or `4:*`.
fn in_set(set: &str, uid: usize, highest: usize) -> bool {
    let number = |word: &str| match word {
        "*" => highest,
        word => word.parse().unwrap(),
    };
    set.split(',').any(|part| {
        let (from, to) = part.split_once(':').unwrap_or((part, part));
        let (from, to) = (number(from), number(to));
        (from.min(to)..=from.max(to)).contains(&uid)
    })
}

fn imap_search(mail: &[Mail], criteria: &str) -> String {
    let mut found = mail.to_vec();
    let mut words = criteria.split_whitespace();
    while let Some(word) = words.next() {
        match word {
            "UID" => {
                let set = words.next().unwrap();
                found.retain(|m| in_set(set, m.uid, mail.len()));
            }
            "SINCE" => {
                let day = words.next().unwrap().trim_matches('"');
                let day = chrono::NaiveDate::parse_from_str(day, "%d-%b-%Y").unwrap();
                found.retain(|m| m.date.date_naive() >= day);
            }
            // No message is read or deleted.
            "SEEN" | "DELETED" => found.clear(),
            "ALL" | "UNSEEN" | "UNDELETED" => {}
            other => panic!("unexpected search for {other}"),
        }
    }
    let uids: Vec<_> = found.iter().map(|m| m.uid.to_string()).collect();
    format!("* SEARCH {}\r\n", uids.join(" "))
}

/// The items of a FETCH, such as `UID`, `FLAGS` and `BODY.PEEK[HEADER]`.
fn imap_items(items: &str) -> Vec<String> {
    let items = items.trim();
    let items = items
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(items);
    let (mut found, mut depth) = (vec![String::new()], 0);
    for c in items.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            ' ' if depth == 0 => {
                found.push(String::new());
                continue;
            }
            _ => {}
        }
        found.last_mut().unwrap().push(c);
    }
    found
}

fn imap_fetch(mail: &[Mail], arguments: &str) -> String {
    let (set, items) = arguments.split_once(' ').unwrap();
    let mut reply = String::new();
    for m in mail.iter().filter(|m| in_set(set, m.uid, mail.len())) {
        let (header, text) = (m.header(), m.text());
        let mut fields = vec![format!("UID {}", m.uid)];
        for item in imap_items(items) {
            fields.push(match item.as_str() {
                "FLAGS" => "FLAGS ()".into(),
                "INTERNALDATE" => format!(
                    "INTERNALDATE \"{}\"",
                    m.date.format("%d-%b-%Y %H:%M:%S +0000")
                ),
                "RFC822.SIZE" => format!("RFC822.SIZE {}", header.len() + text.len()),
                "BODYSTRUCTURE" => format!(
                    "BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" {} 1)",
                    text.len()
                ),
                _ if item.starts_with("BODY.PEEK[") => {
                    let section = &item["BODY.PEEK[".len()..item.find(']').unwrap()];
                    let contents = match section {
                        "" => format!("{header}{text}"),
                        _ if section.contains("SUBJECT") => header.clone(),
                        _ if section.starts_with("HEADER") || section.ends_with("MIME") => {
                            "Content-Type: text/plain; charset=utf-8\r\n\r\n".into()
                        }
                        _ => text.clone(),
                    };
                    format!("BODY[{section}] {{{}}}\r\n{contents}", contents.len())
                }
                _ => continue,
            });
        }
        reply.push_str(&format!("* {} FETCH ({})\r\n", m.uid, fields.join(" ")));
    }
    reply
}

impl Server {
    /// The messages of `folder` whose data the app asked the IMAP server
    /// for, in order, each time that it asked. With `headers`, only the
    /// requests for the headers of a list.
    pub fn imap_fetched(&self, folder: &str, headers: bool) -> Vec<usize> {
        let mail = self.mail_in(folder);
        let mut fetched = Vec::new();
        for line in self.log() {
            let mut words = line.splitn(5, ' ');
            let (_, selected, uid, fetch) =
                (words.next(), words.next(), words.next(), words.next());
            let Some(arguments) = words.next() else {
                continue;
            };
            if selected != Some(folder) || (uid, fetch) != (Some("UID"), Some("FETCH")) {
                continue;
            }
            if arguments.contains(if headers { "SUBJECT" } else { "BODY" }) {
                let set = arguments.split(' ').next().unwrap();
                let uids = mail.iter().map(|m| m.uid);
                fetched.extend(uids.filter(|uid| in_set(set, *uid, mail.len())));
            }
        }
        fetched.sort();
        fetched
    }
}

/// Starts a POP3 server with TOP, which keeps all its mail.
pub async fn pop3_server() -> Server {
    let (server, listener) = Server::bind(&["Inbox"]).await;
    let serving = server.clone();
    tokio::spawn(async move {
        let mut connection = 0;
        while let Ok((stream, _)) = listener.accept().await {
            connection += 1;
            let server = serving.clone();
            tokio::spawn(async move {
                let _ = serve_pop3(server, stream, connection).await;
            });
        }
    });
    server
}

async fn serve_pop3(server: Server, stream: TcpStream, connection: usize) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    stream.write_all(b"+OK ready\r\n").await?;
    // A session does not see mail that comes while it runs.
    let mail = server.mail();
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let command = line.trim_end();
        server.request(format!("{connection} {command}")).await;
        let mut words = command.split(' ');
        let verb = words.next().unwrap_or_default();
        let message = words
            .next()
            .and_then(|number| number.parse::<usize>().ok())
            .and_then(|number| mail.get(number.checked_sub(1)?));
        let each = |item: fn(&Mail) -> String| {
            let lines = mail.iter().map(|m| format!("{} {}\r\n", m.uid, item(m)));
            format!("+OK\r\n{}.\r\n", lines.collect::<String>())
        };
        let reply = match (verb, message) {
            ("CAPA", _) => "+OK\r\nUSER\r\nUIDL\r\nTOP\r\n.\r\n".to_owned(),
            ("USER" | "PASS" | "NOOP", _) => "+OK\r\n".to_owned(),
            ("UIDL", None) => each(|m| m.subject.clone()),
            ("LIST", None) => each(|m| (m.header().len() + m.text().len()).to_string()),
            ("TOP", Some(m)) => format!("+OK\r\n{}.\r\n", m.header()),
            ("RETR", Some(m)) => format!("+OK\r\n{}{}.\r\n", m.header(), m.text()),
            ("QUIT", _) => {
                stream.write_all(b"+OK bye\r\n").await?;
                return Ok(());
            }
            _ => "-ERR unsupported\r\n".to_owned(),
        };
        stream.write_all(reply.as_bytes()).await?;
    }
}

/// Starts the app on `profile`, does what `user` does, and quits. The runtime
/// of the app stops with it, so each of its workers stops where it is.
pub async fn app<T: Send + 'static>(
    profile: &Path,
    user: impl AsyncFnOnce(&Core) -> T + Send + 'static,
) -> T {
    let profile = profile.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let result = runtime.block_on(async {
            let credentials = DevelopmentFileCredentialStore::new(profile.join("passwords.json"));
            let core = Core::start_mail_ui_with_credentials(
                Paths::for_tests(&profile),
                Arc::new(credentials),
            )
            .await
            .unwrap();
            core.start_accounts_now().await;
            user(&core).await
        });
        runtime.shutdown_timeout(Duration::from_secs(5));
        result
    })
    .await
    .unwrap()
}

/// The user adds the account, and has it check only when asked. Its mail
/// history is the one of a new account, six months.
pub async fn add_account(core: &Core, protocol: MailProtocol, port: u16) -> i64 {
    let jmap = protocol == MailProtocol::Jmap;
    let account = core
        .add_account_password(AddPasswordAccountArgs {
            email: "reader@older.example".into(),
            display_name: None,
            username: "reader".into(),
            password: "fixture-secret".into(),
            mail_protocol: protocol,
            jmap_url: if jmap {
                format!("http://127.0.0.1:{port}")
            } else {
                String::new()
            },
            ews_url: String::new(),
            incoming_host: if jmap { "" } else { "127.0.0.1" }.into(),
            incoming_port: if jmap { 0 } else { port },
            smtp_host: String::new(),
            smtp_port: 0,
            smtp_password: None,
            connection: MailConnectionSettings::new(
                ConnectionSecurity::None,
                ConnectionSecurity::None,
            ),
        })
        .await
        .unwrap();
    core.set_account_check_interval(account.id, CheckInterval::Manual)
        .await
        .unwrap();
    account.id
}

pub async fn folder_id(core: &Core, name: &str) -> i64 {
    let folders = core.list_folders(None).await.unwrap();
    let folder = folders.iter().find(|folder| folder.path == name);
    folder.unwrap_or_else(|| panic!("no folder {name}")).id
}

/// The subjects of the mail on this device, in order.
pub async fn stored(core: &Core) -> Vec<String> {
    core.db
        .read(|conn| {
            let mut stmt = conn.prepare("SELECT subject FROM messages ORDER BY subject")?;
            Ok(stmt
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await
        .unwrap()
}

/// If the last check of the account is over, and the store shows that no
/// mail of `folders` is still to come. The values can come from before the app
/// started.
pub async fn settled(core: &Core, account_id: i64, folders: &[&str]) -> bool {
    let folders: Vec<String> = folders.iter().map(|name| name.to_string()).collect();
    core.db
        .read(move |conn| {
            let (protocol, state): (String, String) = conn.query_row(
                "SELECT mail_protocol, sync_state FROM accounts WHERE id = ?1",
                [account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if state != "idle" {
                return Ok(false);
            }
            let mut folder = conn.prepare(
                "SELECT backfill_done, last_seen_uid + 1 >= COALESCE(uidnext, 0),
                    EXISTS (SELECT 1 FROM sync_failures
                            WHERE stage = 'header' AND attempts > 0
                              AND folder_id = folders.id)
                 FROM folders WHERE account_id = ?1 AND path = ?2",
            )?;
            for name in &folders {
                let row = folder
                    .query_row(rusqlite::params![account_id, name], |row| {
                        Ok((
                            row.get::<_, bool>(0)?,
                            row.get::<_, bool>(1)?,
                            row.get::<_, bool>(2)?,
                        ))
                    })
                    .optional()?;
                let Some((listed, read_to_uidnext, failed)) = row else {
                    return Ok(false);
                };
                let done = match protocol.as_str() {
                    "imap" => listed && read_to_uidnext && !failed,
                    "jmap" => listed,
                    _ => true,
                };
                if !done {
                    return Ok(false);
                }
            }
            Ok(match protocol.as_str() {
                "jmap" => conn
                    .query_row(
                        "SELECT email_state IS NOT NULL FROM jmap_sync_state WHERE account_id = ?1",
                        [account_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .unwrap_or(false),
                "pop3" => conn
                    .query_row(
                        "SELECT first_synced_at IS NOT NULL FROM pop3_sync_state
                         WHERE account_id = ?1",
                        [account_id],
                        |row| row.get(0),
                    )
                    .optional()?
                    .unwrap_or(false),
                _ => true,
            })
        })
        .await
        .unwrap()
}

/// Waits until `done` gives true.
pub async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while !done().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "not in time: {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the mail on this device is `expected` and the store shows that
/// no mail of `folders` is still to come.
pub async fn complete(core: &Core, account_id: i64, folders: &[&str], expected: &[String]) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let here = stored(core).await;
        if here == expected && settled(core, account_id, folders).await {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            assert_eq!(here, expected, "not in time: the mail");
            panic!("not in time: the end of the sync of {folders:?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Waits until the text of each message is here too.
pub async fn texts_stored(core: &Core) {
    until("the text of each message", async || {
        core.db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM messages WHERE body_state <> 'cached')",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    })
    .await;
}
