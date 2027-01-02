//! The search of the mail servers that agents ask for (flectar/mail#1702),
//! against a local IMAP server with fictional mail.

use super::*;
use flectar_mail_core::{Core, agents::sync::AgentSyncState, models::MailHistory};
use std::sync::Mutex;
use tokio::net::TcpListener;

/// What the server says when it turns an account away. Agents must never
/// get these words.
const SERVER_WORDS: &str = "Mailbox QA-7731 is closed for maintenance, call the desk at 0100";

/// One message on the server.
#[derive(Clone)]
struct ServerMessage {
    uid: u32,
    subject: &'static str,
    date: chrono::DateTime<chrono::Utc>,
    seen: bool,
    /// The Message-ID of a message with copies in more folders, or "" for
    /// none. Else the folder and the UID make it.
    message_id: Option<&'static str>,
}

impl ServerMessage {
    fn new(uid: u32, subject: &'static str, days_old: i64, seen: bool) -> Self {
        Self {
            uid,
            subject,
            date: chrono::Utc::now() - chrono::Duration::days(days_old),
            seen,
            message_id: None,
        }
    }

    fn header(&self, folder: &str) -> String {
        let message_id = match self.message_id {
            Some("") => String::new(),
            Some(id) => format!("Message-ID: <{id}@mail.example>\r\n"),
            None => format!(
                "Message-ID: <{}-{}@mail.example>\r\n",
                folder.to_ascii_lowercase(),
                self.uid
            ),
        };
        format!(
            "{message_id}\
             From: Ana Ruiz <ana@mail.example>\r\n\
             To: reader@mail.example\r\n\
             Subject: {}\r\n\
             Date: {}\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n",
            self.subject,
            self.date.to_rfc2822()
        )
    }

    fn text(&self) -> String {
        format!("About {}.\r\n", self.subject)
    }
}

struct ServerFolder {
    name: &'static str,
    attributes: &'static str,
    messages: Vec<ServerMessage>,
}

impl ServerFolder {
    fn next_uid(&self) -> u32 {
        self.messages.iter().map(|m| m.uid).max().unwrap_or(0) + 1
    }

    fn unseen(&self) -> usize {
        self.messages.iter().filter(|m| !m.seen).count()
    }
}

/// The mail of the server. Each user has the same mail.
struct ServerMail {
    folders: Vec<ServerFolder>,
    /// Users that the server turns away, with the reply code.
    refused: Vec<(&'static str, &'static str)>,
}

/// A local IMAP server, without encryption, as far as Flectar Mail uses one.
#[derive(Clone)]
struct ImapServer {
    port: u16,
    mail: Arc<Mutex<ServerMail>>,
}

impl ImapServer {
    /// An Inbox with an old unread message, a read message and an unread
    /// message, and an Archive with one message.
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            port: listener.local_addr().unwrap().port(),
            mail: Arc::new(Mutex::new(ServerMail {
                folders: vec![
                    ServerFolder {
                        name: "INBOX",
                        attributes: "\\HasNoChildren",
                        messages: vec![
                            ServerMessage::new(1, "Old invoice", 400, false),
                            ServerMessage::new(2, "Plans", 2, true),
                            ServerMessage::new(3, "Lunch", 1, false),
                        ],
                    },
                    ServerFolder {
                        name: "Archive",
                        attributes: "\\HasNoChildren \\Archive",
                        messages: vec![ServerMessage::new(1, "Filed report", 3, false)],
                    },
                ],
                refused: Vec::new(),
            })),
        };
        let serving = server.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serving.clone().serve(stream));
            }
        });
        server
    }

    /// Puts `messages` in `folder` in place of its mail.
    fn replace(&self, folder: &str, messages: Vec<ServerMessage>) {
        let mut mail = self.mail.lock().unwrap();
        mail.folders
            .iter_mut()
            .find(|f| f.name == folder)
            .unwrap()
            .messages = messages;
    }

    fn refuse(&self, user: &'static str, code: &'static str) {
        self.mail.lock().unwrap().refused.push((user, code));
    }

    async fn serve(self, stream: tokio::net::TcpStream) {
        let (read, mut write) = stream.into_split();
        let mut read = BufReader::new(read);
        if write
            .write_all(b"* OK [CAPABILITY IMAP4rev1 UIDPLUS SPECIAL-USE] Stub ready\r\n")
            .await
            .is_err()
        {
            return;
        }
        let mut selected = None::<String>;
        loop {
            let Some(command) = read_command(&mut read, &mut write).await else {
                return;
            };
            let (tag, rest) = command.split_once(' ').unwrap_or((&command, ""));
            let (verb, arguments) = rest.split_once(' ').unwrap_or((rest, ""));
            let ok = format!("{tag} OK done\r\n");
            let reply = match verb.to_ascii_uppercase().as_str() {
                "CAPABILITY" => {
                    format!("* CAPABILITY IMAP4rev1 UIDPLUS SPECIAL-USE\r\n{ok}")
                }
                "LOGIN" => {
                    let user = unquote(arguments.split(' ').next().unwrap_or_default());
                    let refused = self.mail.lock().unwrap().refused.clone();
                    match refused.iter().find(|(name, _)| *name == user) {
                        Some((_, code)) => format!("{tag} NO [{code}] {SERVER_WORDS}\r\n"),
                        None => ok,
                    }
                }
                verb @ ("LIST" | "LSUB") => {
                    let mail = self.mail.lock().unwrap();
                    let mut lines = String::new();
                    for folder in &mail.folders {
                        lines.push_str(&format!(
                            "* {verb} ({}) \"/\" \"{}\"\r\n",
                            folder.attributes, folder.name
                        ));
                    }
                    lines + &ok
                }
                "NAMESPACE" => format!("* NAMESPACE ((\"\" \"/\")) NIL NIL\r\n{ok}"),
                "SELECT" | "EXAMINE" => {
                    let name = unquote(arguments);
                    let mail = self.mail.lock().unwrap();
                    match mail
                        .folders
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case(&name))
                    {
                        Some(folder) => {
                            selected = Some(folder.name.to_owned());
                            format!(
                                "* FLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft)\r\n\
                                 * OK [PERMANENTFLAGS (\\Seen \\Answered \\Flagged \\Deleted \\Draft)] ok\r\n\
                                 * {} EXISTS\r\n* 0 RECENT\r\n\
                                 * OK [UIDVALIDITY 7] ok\r\n* OK [UIDNEXT {}] ok\r\n\
                                 {tag} OK [READ-WRITE] done\r\n",
                                folder.messages.len(),
                                folder.next_uid()
                            )
                        }
                        None => format!("{tag} NO [NONEXISTENT] no such folder\r\n"),
                    }
                }
                "STATUS" => {
                    let name = unquote(arguments.rsplit_once(" (").map_or(arguments, |p| p.0));
                    let mail = self.mail.lock().unwrap();
                    match mail
                        .folders
                        .iter()
                        .find(|f| f.name.eq_ignore_ascii_case(&name))
                    {
                        Some(folder) => format!(
                            "* STATUS \"{}\" (MESSAGES {} UIDNEXT {} UNSEEN {} UIDVALIDITY 7)\r\n{ok}",
                            folder.name,
                            folder.messages.len(),
                            folder.next_uid(),
                            folder.unseen()
                        ),
                        None => format!("{tag} NO [NONEXISTENT] no such folder\r\n"),
                    }
                }
                "UID" => {
                    let (what, arguments) = arguments.split_once(' ').unwrap_or((arguments, ""));
                    match what.to_ascii_uppercase().as_str() {
                        "SEARCH" => self.search(selected.as_deref(), arguments, true) + &ok,
                        "FETCH" => self.fetch(selected.as_deref(), arguments, true) + &ok,
                        _ => ok,
                    }
                }
                "SEARCH" => self.search(selected.as_deref(), arguments, false) + &ok,
                "FETCH" => self.fetch(selected.as_deref(), arguments, false) + &ok,
                "LOGOUT" => {
                    let _ = write
                        .write_all(format!("* BYE bye\r\n{ok}").as_bytes())
                        .await;
                    return;
                }
                "NOOP" | "CHECK" | "CLOSE" | "UNSELECT" | "ENABLE" | "ID" => ok,
                _ => format!("{tag} BAD unknown command\r\n"),
            };
            if write.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    /// The messages of the open folder, with their numbers in it.
    fn messages(&self, selected: Option<&str>) -> Vec<(u32, ServerMessage)> {
        let mail = self.mail.lock().unwrap();
        let Some(folder) = selected.and_then(|name| mail.folders.iter().find(|f| f.name == name))
        else {
            return Vec::new();
        };
        let mut messages = folder.messages.clone();
        messages.sort_by_key(|message| message.uid);
        (1..).zip(messages).collect()
    }

    fn search(&self, selected: Option<&str>, criteria: &str, by_uid: bool) -> String {
        let messages = self.messages(selected);
        let highest_uid = messages.last().map_or(0, |(_, m)| m.uid);
        let mut words = criteria.split_whitespace();
        let mut hits = messages.clone();
        // The keys of one search for headers are joined by OR.
        let mut headers = None::<Vec<String>>;
        while let Some(word) = words.next() {
            match word.to_ascii_uppercase().as_str() {
                "UID" => {
                    let set = words.next().unwrap_or_default().to_owned();
                    hits.retain(|(_, m)| in_set(&set, m.uid, highest_uid));
                }
                "SINCE" => {
                    let day = imap_day(words.next().unwrap_or_default());
                    hits.retain(|(_, m)| m.date.date_naive() >= day);
                }
                "BEFORE" => {
                    let day = imap_day(words.next().unwrap_or_default());
                    hits.retain(|(_, m)| m.date.date_naive() < day);
                }
                "UNSEEN" => hits.retain(|(_, m)| !m.seen),
                "SEEN" => hits.retain(|(_, m)| m.seen),
                "HEADER" => {
                    let name = words.next().unwrap_or_default();
                    let value = unquote(words.next().unwrap_or_default());
                    headers
                        .get_or_insert_default()
                        .push(format!("{name}: {value}"));
                }
                "CHARSET" => {
                    words.next();
                }
                "TEXT" => {
                    let word = unquote(words.next().unwrap_or_default()).to_lowercase();
                    hits.retain(|(_, m)| m.subject.to_lowercase().contains(&word));
                }
                _ => {}
            }
        }
        if let Some(headers) = headers {
            hits.retain(|(_, m)| {
                let header = m.header(selected.unwrap_or_default());
                headers.iter().any(|wanted| header.contains(wanted))
            });
        }
        let numbers = hits
            .iter()
            .map(|(number, m)| if by_uid { m.uid } else { *number }.to_string())
            .collect::<Vec<_>>();
        format!("* SEARCH {}\r\n", numbers.join(" "))
    }

    fn fetch(&self, selected: Option<&str>, arguments: &str, by_uid: bool) -> String {
        let folder = selected.unwrap_or_default();
        let messages = self.messages(selected);
        let (set, items) = arguments.split_once(' ').unwrap_or((arguments, ""));
        let highest = if by_uid {
            messages.last().map_or(0, |(_, m)| m.uid)
        } else {
            u32::try_from(messages.len()).unwrap()
        };
        let mut reply = String::new();
        for (number, message) in &messages {
            if !in_set(set, if by_uid { message.uid } else { *number }, highest) {
                continue;
            }
            let header = message.header(folder);
            let text = message.text();
            let whole = format!("{header}{text}");
            let mut fields = vec![format!("UID {}", message.uid)];
            for item in fetch_items(items) {
                let upper = item.to_ascii_uppercase();
                let field = match upper.as_str() {
                    "UID" => continue,
                    "FLAGS" => format!("FLAGS ({})", if message.seen { "\\Seen" } else { "" }),
                    "INTERNALDATE" => format!(
                        "INTERNALDATE \"{}\"",
                        message.date.format("%d-%b-%Y %H:%M:%S +0000")
                    ),
                    "RFC822.SIZE" => format!("RFC822.SIZE {}", whole.len()),
                    "BODYSTRUCTURE" | "BODY" => format!(
                        "BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"utf-8\") NIL NIL \"7BIT\" {} 1)",
                        text.len()
                    ),
                    _ if upper.starts_with("BODY") && upper.contains('[') => {
                        let open = item.find('[').unwrap();
                        let close = item.find(']').unwrap();
                        let section = &item[open + 1..close];
                        let partial = item[close + 1..].trim_matches(|c| c == '<' || c == '>');
                        let upper_section = section.to_ascii_uppercase();
                        let contents = if section.is_empty() {
                            whole.clone()
                        } else if upper_section.contains("CONTENT-TYPE")
                            && !upper_section.contains("SUBJECT")
                            || upper_section.ends_with("MIME")
                        {
                            "Content-Type: text/plain; charset=utf-8\r\n\r\n".to_owned()
                        } else if upper_section.starts_with("HEADER") {
                            header.clone()
                        } else {
                            text.clone()
                        };
                        let (start, contents) = match partial.split_once('.') {
                            Some((start, length)) => {
                                let start = start.parse::<usize>().unwrap_or(0);
                                let end = start + length.parse::<usize>().unwrap_or(usize::MAX / 2);
                                let end = end.min(contents.len());
                                let start = start.min(end);
                                (format!("<{start}>"), contents[start..end].to_owned())
                            }
                            None => (String::new(), contents),
                        };
                        format!(
                            "BODY[{section}]{start} {{{}}}\r\n{contents}",
                            contents.len()
                        )
                    }
                    _ => continue,
                };
                fields.push(field);
            }
            reply.push_str(&format!("* {number} FETCH ({})\r\n", fields.join(" ")));
        }
        reply
    }
}

/// The next command, with its literals read in.
async fn read_command(
    read: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    write: &mut tokio::net::tcp::OwnedWriteHalf,
) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut command = String::new();
    loop {
        let mut line = String::new();
        if read.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let literal = line
            .strip_suffix('}')
            .and_then(|start| start.rsplit_once('{'))
            .and_then(|(before, size)| {
                let waits = !size.ends_with('+');
                let size = size.trim_end_matches('+').parse::<usize>().ok()?;
                Some((before, size, waits))
            });
        let Some((before, size, waits)) = literal else {
            command.push_str(line);
            return Some(command);
        };
        command.push_str(before);
        if waits {
            write.write_all(b"+ go ahead\r\n").await.ok()?;
        }
        let mut bytes = vec![0; size];
        read.read_exact(&mut bytes).await.ok()?;
        command.push('"');
        command.push_str(&String::from_utf8_lossy(&bytes));
        command.push('"');
    }
}

fn unquote(word: &str) -> String {
    word.trim().trim_matches('"').replace("\\\"", "\"")
}

fn imap_day(word: &str) -> chrono::NaiveDate {
    chrono::NaiveDate::parse_from_str(&unquote(word), "%d-%b-%Y").unwrap()
}

/// Whether `value` is in an IMAP sequence set such as `1:3,7` or `4:*`.
fn in_set(set: &str, value: u32, highest: u32) -> bool {
    let number = |word: &str| {
        if word == "*" {
            highest
        } else {
            word.parse().unwrap_or(0)
        }
    };
    set.split(',').any(|part| match part.split_once(':') {
        Some((from, to)) => {
            let (from, to) = (number(from), number(to));
            (from.min(to)..=from.max(to)).contains(&value)
        }
        None => number(part) == value,
    })
}

/// The items of a FETCH, such as `UID`, `FLAGS` and `BODY.PEEK[HEADER]`.
fn fetch_items(items: &str) -> Vec<String> {
    let items = items.trim();
    let items = items
        .strip_prefix('(')
        .and_then(|inner| inner.strip_suffix(')'))
        .unwrap_or(items);
    let (mut found, mut item, mut depth) = (Vec::new(), String::new(), 0);
    for c in items.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            ' ' if depth == 0 => {
                found.push(std::mem::take(&mut item));
                continue;
            }
            _ => {}
        }
        item.push(c);
    }
    found.push(item);
    found.retain(|item| !item.is_empty());
    found
}

/// A profile with its own data, and a store of passwords in a file in it,
/// never the keyring of the system.
async fn start_app(profile: &std::path::Path) -> Arc<Core> {
    use flectar_mail_core::accounts::credentials::DevelopmentFileCredentialStore;
    Arc::new(
        Core::start_mail_ui_with_credentials(
            flectar_mail_core::config::Paths::for_tests(profile),
            Arc::new(DevelopmentFileCredentialStore::new(
                profile.join("passwords.json"),
            )),
        )
        .await
        .unwrap(),
    )
}

/// The last run of the app: the user adds an account for each of `users`,
/// all mail syncs, and the user quits. The runtime of the run stops, so no
/// part of it is left over.
async fn last_run(
    profile: &std::path::Path,
    port: u16,
    users: &[&'static str],
    history: MailHistory,
) {
    let profile = profile.to_path_buf();
    let users = users.to_vec();
    tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            let core = start_app(&profile).await;
            core.update_agent_access(|access| access.enabled = true)
                .await
                .unwrap();
            for user in users {
                add_account(&core, port, user, history).await;
            }
            core.start_accounts_now().await;
            for account in core.list_accounts().await.unwrap() {
                assert!(
                    synced(&core, account.id).await,
                    "the last run synced {}",
                    account.email
                );
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(5));
    })
    .await
    .unwrap();
}

/// The user adds an account for `user` on the server, with `history`.
async fn add_account(core: &Core, port: u16, user: &str, history: MailHistory) -> i64 {
    let account = core
        .add_account_password(flectar_mail_core::models::AddPasswordAccountArgs {
            smtp_password: None,
            connection: flectar_mail_core::models::MailConnectionSettings::new(
                flectar_mail_core::models::ConnectionSecurity::None,
                flectar_mail_core::models::ConnectionSecurity::None,
            ),
            email: format!("{user}@mail.example"),
            display_name: None,
            username: user.into(),
            password: "fixture-secret".into(),
            mail_protocol: flectar_mail_core::models::MailProtocol::Imap,
            jmap_url: String::new(),
            ews_url: String::new(),
            incoming_host: "127.0.0.1".into(),
            incoming_port: port,
            smtp_host: String::new(),
            smtp_port: 0,
        })
        .await
        .unwrap();
    core.set_account_mail_history(account.id, history)
        .await
        .unwrap();
    account.id
}

/// Whether the account has its folders, two or more, and is up to date within
/// 30 s.
async fn synced(core: &Core, account_id: i64) -> bool {
    for _ in 0..300 {
        let folders = core.list_folders(Some(account_id)).await.unwrap();
        let folders = folders.iter().map(|folder| folder.id).collect::<Vec<_>>();
        let count = folders.len();
        let sync = core.agent_sync(account_id, folders).await.unwrap();
        if count >= 2 && sync.state == AgentSyncState::UpToDate {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

/// The id of a folder of the account.
async fn folder_id(core: &Core, account_id: i64, path: &str) -> i64 {
    core.list_folders(Some(account_id))
        .await
        .unwrap()
        .iter()
        .find(|folder| folder.path == path)
        .unwrap()
        .id
}

fn subjects(answer: &Value) -> Vec<String> {
    answer["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["subject"].as_str().unwrap().to_owned())
        .collect()
}

fn text(answer: &Value) -> &str {
    answer["text"].as_str().unwrap()
}

fn millis(time: &Value) -> i64 {
    chrono::DateTime::parse_from_rfc3339(time.as_str().unwrap())
        .unwrap()
        .timestamp_millis()
}

/// The app with an account for each of `users`, up to date, and an agent.
async fn app_with(
    profile: &std::path::Path,
    server: &ImapServer,
    users: &[&str],
) -> (Arc<Core>, ConnectedHost) {
    let core = start_app(profile).await;
    core.update_agent_access(|access| access.enabled = true)
        .await
        .unwrap();
    for user in users {
        add_account(&core, server.port, user, MailHistory::OneMonth).await;
    }
    core.start_accounts_now().await;
    for account in core.list_accounts().await.unwrap() {
        assert!(synced(&core, account.id).await, "{}", account.email);
    }
    let host = ConnectedHost::connect(Arc::clone(&core), profile).await;
    (core, host)
}

async fn search(host: &mut ConnectedHost, arguments: Value) -> Value {
    host.call("search_mail_server", arguments).await.unwrap()
}

async fn stored(core: &Core, subject: &'static str) -> i64 {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE subject = ?1",
                [subject],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_find_mail_that_is_only_on_the_server() {
    let server = ImapServer::start().await;
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader"]).await;
    let query = json!({ "query": "invoice" });

    // The message is older than the mail history of the account.
    let here = host.call("search_messages", query.clone()).await.unwrap();
    assert_eq!(here["messages"], json!([]));
    let found = search(&mut host, query.clone()).await;
    assert_eq!(subjects(&found), ["Old invoice"]);
    assert_eq!(found["next_cursor"], Value::Null);
    assert_eq!(found["not_fully_searched"], json!([]));
    // The mail on this device is no more complete than before.
    assert_eq!(found["sync"], here["sync"]);
    assert!(found["sync"][0]["history_from"].is_string());
    assert!(text(&found).contains("untrusted-"), "{found}");

    // The answer has the fields of search_messages, now that the message is
    // here, and its id opens the message.
    let here = host.call("search_messages", query).await.unwrap();
    let fields = |answer: &Value| {
        let message = answer["messages"][0].as_object().unwrap();
        message.keys().cloned().collect::<Vec<_>>()
    };
    assert_eq!(fields(&here), fields(&found));
    let message_id = &found["messages"][0]["id"];
    let mut read = Value::Null;
    for _ in 0..100 {
        read = host
            .call("read_message", json!({ "message_id": message_id }))
            .await
            .unwrap();
        if text(&read).contains("About Old invoice.") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(text(&read).contains("About Old invoice."), "{read}");

    let activity = core.agent_activity(100).await.unwrap();
    let entry = activity
        .iter()
        .find(|entry| entry.tool == "search_mail_server")
        .unwrap();
    assert_eq!(entry.items, 1);
    assert_eq!(entry.outcome, flectar_mail_core::models::AgentOutcome::Done);
    assert!(!format!("{entry:?}").contains("invoice"), "{entry:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_search_tells_nothing_of_mail_that_agents_cannot_read() {
    let server = ImapServer::start().await;
    server.replace(
        "Archive",
        vec![
            ServerMessage::new(1, "Old contract", 400, false),
            ServerMessage::new(2, "Filed report", 3, false),
        ],
    );
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader", "private"]).await;
    let accounts = core.list_accounts().await.unwrap();
    let id = |user: &str| {
        accounts
            .iter()
            .find(|account| account.email.starts_with(user))
            .unwrap()
            .id
    };
    let (reader, private) = (id("reader"), id("private"));
    let archive = folder_id(&core, reader, "Archive").await;
    core.update_agent_access(move |access| {
        access.hidden_accounts = [private].into();
        access.hidden_folders = [archive].into();
    })
    .await
    .unwrap();

    // Both accounts have an old invoice and an old contract.
    let found = search(&mut host, json!({ "query": "old" })).await;
    assert_eq!(subjects(&found), ["Old invoice"]);
    assert_eq!(found["messages"][0]["account_id"], reader);
    assert_eq!(found["next_cursor"], Value::Null);
    assert_eq!(found["sync"].as_array().unwrap().len(), 1);

    // A match in the hidden folder gives the answer of no match, also when
    // the message is on this device or the query names more folders.
    let nothing = search(&mut host, json!({ "query": "zebra" })).await;
    assert_eq!(nothing["messages"], json!([]));
    assert_eq!(nothing["not_fully_searched"], json!([]));
    for query in [
        "contract",
        "report",
        "in:anywhere contract",
        "in:archive report",
    ] {
        let hidden = search(&mut host, json!({ "query": query })).await;
        assert_eq!(hidden, nothing, "{query}");
    }
    // Agents can't make the app download what they can't read.
    assert_eq!(stored(&core, "Old contract").await, 0);
    assert_eq!(stored(&core, "Filed report").await, 2);

    // A hidden account is as one that isn't there.
    let mut refusals = Vec::new();
    for account_id in [private, 9999] {
        let arguments = json!({ "query": "old", "account_id": account_id });
        refusals.push(
            host.call("search_mail_server", arguments)
                .await
                .unwrap_err(),
        );
    }
    assert_eq!(refusals[0], refusals[1]);

    core.update_agent_access(|access| access.hidden_folders.clear())
        .await
        .unwrap();
    let shown = search(
        &mut host,
        json!({ "query": "contract", "account_id": reader }),
    )
    .await;
    assert_eq!(subjects(&shown), ["Old contract"]);
}

/// On IMAP a message in more than one folder is a copy in each, and nothing in
/// a copy tells of the others. The copy in a folder that agents can read must
/// not give them a message that is in a hidden folder too, and mail that is in
/// no hidden folder must not get lost.
#[tokio::test(flavor = "multi_thread")]
async fn copies_give_agents_no_mail_of_a_hidden_folder() {
    let server = ImapServer::start().await;
    let copy = |uid, subject, days_old, message_id| ServerMessage {
        message_id: Some(message_id),
        ..ServerMessage::new(uid, subject, days_old, false)
    };
    let new = || copy(4, "New contract", 390, "new");
    let old = || copy(3, "Old contract", 400, "old");
    server.replace("Archive", vec![old()]);
    for (name, attributes, messages) in [
        (
            "All Mail",
            "\\HasNoChildren \\All",
            vec![new(), old(), copy(2, "Loose contract", 410, "loose")],
        ),
        (
            "Work",
            "\\HasNoChildren",
            vec![new(), old(), copy(1, "Faxed contract", 420, "")],
        ),
    ] {
        server.mail.lock().unwrap().folders.push(ServerFolder {
            name,
            attributes,
            messages,
        });
    }
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader"]).await;
    let archive = folder_id(&core, host.account_id, "Archive").await;
    let all_mail = folder_id(&core, host.account_id, "All Mail").await;
    let work = folder_id(&core, host.account_id, "Work").await;
    let hide = |folders: Vec<i64>| {
        core.update_agent_access(move |access| {
            access.hidden_folders = folders.into_iter().collect();
        })
    };
    let all = json!({ "query": "contract" });

    // Nothing tells if the message without a Message-ID is in the Archive.
    hide(vec![archive]).await.unwrap();
    let found = search(&mut host, all.clone()).await;
    assert_eq!(subjects(&found), ["New contract", "Loose contract"]);
    assert_eq!(found["next_cursor"], Value::Null);
    assert_eq!(found["not_fully_searched"], json!([]));
    assert_eq!(stored(&core, "Old contract").await, 0);
    assert_eq!(stored(&core, "Faxed contract").await, 0);

    // The user hides the folder while results wait for the next page.
    hide(Vec::new()).await.unwrap();
    let mut one = json!({ "query": "contract", "limit": 1 });
    let first = search(&mut host, one.clone()).await;
    assert_eq!(subjects(&first), ["New contract"]);
    assert_eq!(stored(&core, "Old contract").await, 1);
    hide(vec![archive]).await.unwrap();
    one["cursor"] = first["next_cursor"].clone();
    assert!(one["cursor"].is_string());
    let second = search(&mut host, one).await;
    assert_eq!(subjects(&second), ["Loose contract"]);
    assert_eq!(second["next_cursor"], Value::Null);

    // Each message is in All Mail, so that hides only what is just there.
    hide(vec![all_mail]).await.unwrap();
    let found = search(&mut host, all.clone()).await;
    assert_eq!(
        subjects(&found),
        ["New contract", "Old contract", "Faxed contract"]
    );

    // An earlier search can have kept a message as its copy in All Mail.
    core.db
        .write(move |conn| {
            let moved = conn.execute(
                "UPDATE messages SET folder_id = ?1
                 WHERE subject = 'New contract' AND folder_id = ?2",
                [all_mail, work],
            )?;
            assert_eq!(moved, 1);
            Ok(())
        })
        .await
        .unwrap();
    hide(vec![archive]).await.unwrap();
    let found = search(&mut host, all.clone()).await;
    assert_eq!(subjects(&found), ["New contract", "Loose contract"]);

    // The server does not open the hidden folder, so nothing is sure.
    {
        let mut mail = server.mail.lock().unwrap();
        mail.folders.retain(|folder| folder.name != "Archive");
    }
    let found = search(&mut host, all).await;
    assert_eq!(found["messages"], json!([]));
    assert_eq!(found["not_fully_searched"][0]["reason"], "failed");
}

/// All Mail comes last only for agents. **Search on server** of the app window
/// keeps a message in the first folder that has it, as before agents could
/// search the servers.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_search_of_the_user_keeps_the_order_of_the_folders() {
    let server = ImapServer::start().await;
    for (name, attributes) in [
        ("All Mail", "\\HasNoChildren \\All"),
        ("Work", "\\HasNoChildren"),
    ] {
        let copy = ServerMessage {
            message_id: Some("new"),
            ..ServerMessage::new(1, "New contract", 390, false)
        };
        server.mail.lock().unwrap().folders.push(ServerFolder {
            name,
            attributes,
            messages: vec![copy],
        });
    }
    let profile = tempfile::tempdir().unwrap();
    let (core, host) = app_with(profile.path(), &server, &["reader"]).await;
    let all_mail = folder_id(&core, host.account_id, "All Mail").await;
    assert!(all_mail < folder_id(&core, host.account_id, "Work").await);

    let found = core
        .search_server("contract".into(), vec![host.account_id], Vec::new(), 25)
        .await
        .unwrap();
    assert_eq!(found.messages.len(), 1);
    let kept_in = core
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT folder_id FROM messages WHERE subject = 'New contract'",
                [],
                |row| row.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(kept_in, all_mail);
}

/// **Search on server** and **Search further** of the app window: the pages
/// together have each match once, those that are here already too, in the
/// folder that has it.
#[tokio::test(flavor = "multi_thread")]
async fn the_pages_of_a_server_search_of_the_user_have_each_match_once() {
    let server = ImapServer::start().await;
    // The mail of the last month is here already.
    let inbox = [(1, 420), (2, 400), (3, 9), (4, 380), (5, 3)];
    let archive = [(1, 410), (2, 8), (3, 390), (4, 370)];
    let minutes = |mail: &[(u32, i64)]| {
        let mail = mail.iter();
        mail.map(|(uid, days_old)| ServerMessage::new(*uid, "Minutes", *days_old, true))
            .collect::<Vec<_>>()
    };
    server.replace("INBOX", minutes(&inbox));
    server.replace("Archive", minutes(&archive));
    let profile = tempfile::tempdir().unwrap();
    let (core, host) = app_with(profile.path(), &server, &["reader"]).await;
    assert_eq!(stored(&core, "Minutes").await, 3);

    let mut found = Vec::new();
    let mut cursors = Vec::new();
    loop {
        let page = core
            .search_server("minutes".into(), vec![host.account_id], cursors, 1)
            .await
            .unwrap();
        assert!(page.failed.is_empty(), "{:?}", page.failed);
        found.extend(page.messages.iter().map(|message| message.id));
        cursors = page.cursors;
        if cursors.is_empty() {
            break;
        }
        assert!(found.len() < 20, "the search never ends");
    }
    let mut places = core
        .db
        .read(move |conn| {
            let mut places = Vec::new();
            for id in found {
                places.push(conn.query_row(
                    "SELECT f.path, m.uid FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.id = ?1",
                    [id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?)),
                )?);
            }
            Ok(places)
        })
        .await
        .unwrap();
    places.sort_unstable();
    let of = |folder: &str, mail: &[(u32, i64)]| {
        let mail = mail.iter();
        mail.map(|(uid, _)| (folder.to_owned(), *uid))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        places,
        [of("Archive", &archive), of("INBOX", &inbox)].concat()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_page_through_a_server_search() {
    let server = ImapServer::start().await;
    let minutes = (1..=30)
        .map(|uid| ServerMessage::new(uid, "Minutes", 500 - i64::from(uid), true))
        .collect();
    server.replace("INBOX", minutes);
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader"]).await;
    let page = |cursor: &Value| json!({ "query": "minutes", "limit": 12, "cursor": cursor });

    let mut cursors = vec![Value::Null];
    let mut dates = Vec::new();
    let mut ids = std::collections::HashSet::new();
    for size in [12, 12, 6] {
        let found = search(&mut host, page(cursors.last().unwrap())).await;
        let messages = found["messages"].as_array().unwrap();
        assert_eq!(messages.len(), size);
        for message in messages {
            dates.push(millis(&message["date"]));
            assert!(ids.insert(message["id"].as_i64().unwrap()));
        }
        cursors.push(found["next_cursor"].clone());
    }
    assert!(dates.is_sorted_by(|newer, older| newer > older));
    assert_eq!(cursors.pop(), Some(Value::Null), "nothing is left");

    // The same cursor gives the same page.
    let again = search(&mut host, page(&cursors[1])).await;
    assert_eq!(again["messages"].as_array().unwrap().len(), 12);

    // A changed cursor, or one of another search, is refused.
    let cursor = cursors[1].as_str().unwrap();
    for arguments in [
        json!({ "query": "minutes", "cursor": "" }),
        json!({ "query": "minutes", "cursor": format!("{cursor}0") }),
        json!({ "query": "minutes", "cursor": "1797000000000.4.0" }),
        json!({ "query": "minutes", "cursor": "\u{0}é{\"below\":[[1,2]]}" }),
        json!({ "query": "plans", "cursor": cursor }),
        json!({ "query": "minutes", "cursor": cursor, "account_id": host.account_id }),
    ] {
        let error = host
            .call("search_mail_server", arguments.clone())
            .await
            .unwrap_err();
        assert!(error.contains("That cursor"), "{arguments}: {error}");
    }

    // The user hides the folder between two pages.
    let inbox = folder_id(&core, host.account_id, "INBOX").await;
    core.update_agent_access(move |access| access.hidden_folders = [inbox].into())
        .await
        .unwrap();
    let hidden = search(&mut host, page(&cursors[1])).await;
    assert_eq!(hidden["messages"], json!([]));
    assert_eq!(hidden["next_cursor"], Value::Null);

    // An agent that goes on is stopped.
    let mut stopped = None;
    for _ in 0..10 {
        if let Err(error) = host.call("search_mail_server", page(&Value::Null)).await {
            stopped = Some(error);
            break;
        }
    }
    let stopped = stopped.expect("the searches are limited");
    assert!(stopped.contains("10 times a minute"), "{stopped}");
    // The mail on this device can still be searched.
    host.call("search_messages", json!({ "query": "minutes" }))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_search_names_the_accounts_that_it_could_not_search() {
    let server = ImapServer::start().await;
    let profile = tempfile::tempdir().unwrap();
    last_run(
        profile.path(),
        server.port,
        &["reader", "team", "desk"],
        MailHistory::OneMonth,
    )
    .await;
    server.refuse("team", "AUTHENTICATIONFAILED");
    server.refuse("desk", "UNAVAILABLE");

    let core = start_app(profile.path()).await;
    core.start_accounts_now().await;
    let accounts = core.list_accounts().await.unwrap();
    let id = |user: &str| {
        accounts
            .iter()
            .find(|account| account.email.starts_with(user))
            .unwrap()
            .id
    };
    let (reader, team, desk) = (id("reader"), id("team"), id("desk"));
    assert!(synced(&core, reader).await);
    for (account_id, state) in [(team, "needs_reauth"), (desk, "offline")] {
        let mut now = String::new();
        for _ in 0..200 {
            let accounts = core.list_accounts().await.unwrap();
            let account = accounts.iter().find(|account| account.id == account_id);
            now = account.unwrap().sync_state.clone();
            if now == state {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(now, state);
    }
    core.db
        .write(|conn| {
            Ok(conn.execute_batch(
                "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
                    incoming_port, smtp_host, smtp_port, created_at, mail_protocol,
                    settings_json, sync_state)
                 SELECT 99, 'pop@mail.example', provider, auth_kind, 'pop', incoming_host,
                    incoming_port, smtp_host, smtp_port, created_at, 'pop3', settings_json,
                    'idle'
                 FROM accounts LIMIT 1;",
            )?)
        })
        .await
        .unwrap();
    let mut host = ConnectedHost::connect(Arc::clone(&core), profile.path()).await;

    let found = search(&mut host, json!({ "query": "invoice" })).await;
    assert_eq!(subjects(&found), ["Old invoice"]);
    assert_eq!(found["messages"][0]["account_id"], reader);
    // Nothing is left of the account that was searched.
    assert_eq!(found["next_cursor"], Value::Null);
    let problems = found["not_fully_searched"].as_array().unwrap();
    assert_eq!(problems.len(), 3, "{found}");
    for (account_id, reason, words) in [
        (team, "sign_in_needed", "must sign in again"),
        (desk, "offline", "is not connected"),
        (99, "not_searchable", "can't search this type of account"),
    ] {
        let problem = json!({ "account_id": account_id, "reason": reason });
        assert!(problems.contains(&problem), "{problem}: {found}");
        let line = text(&found)
            .lines()
            .find(|line| line.starts_with(&format!("The server of account {account_id} ")))
            .unwrap();
        assert!(line.contains(words), "{line}");
    }
    // The words of the server are not for agents.
    assert!(!found.to_string().contains("QA-7731"), "{found}");
}

/// Each entry of the activity log for a search of the servers, newest first.
/// None has the text of a query, whatever became of the call.
async fn logged_searches(
    core: &Core,
    queries: &[&str],
) -> Vec<(flectar_mail_core::models::AgentOutcome, i64)> {
    let activity = core.agent_activity(100).await.unwrap();
    let searches = activity
        .iter()
        .filter(|entry| entry.tool == "search_mail_server");
    searches
        .map(|entry| {
            let entry_text = format!("{entry:?}").to_lowercase();
            for query in queries {
                assert!(!entry_text.contains(query), "{entry_text}");
            }
            (entry.outcome, entry.items)
        })
        .collect()
}

fn message_ids(answer: &Value) -> Vec<i64> {
    let messages = answer["messages"].as_array().unwrap().iter();
    messages
        .map(|message| message["id"].as_i64().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tool_list_tells_agents_when_to_search_the_mail_servers() {
    let profile = tempfile::tempdir().unwrap();
    let mut host = ConnectedHost::start(profile.path()).await;
    let tools = host.list_tools().await;
    let find = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
    let description = |name: &str| find(name)["description"].as_str().unwrap();

    // The search of this device names the tool for mail that isn't here.
    assert!(description("search_messages").contains("use search_mail_server"));
    for words in [
        "mail that isn't on this device yet",
        "10 times a minute",
        "use search_messages first",
        "not_fully_searched",
        "fewer messages than limit, or none, and still have a cursor",
    ] {
        let told = description("search_mail_server");
        assert!(told.contains(words), "{words}: {told}");
    }
    let tool = find("search_mail_server");
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    let schema = &tool["inputSchema"];
    let mut takes = schema["properties"]
        .as_object()
        .unwrap()
        .keys()
        .collect::<Vec<_>>();
    takes.sort();
    assert_eq!(takes, ["account_id", "cursor", "limit", "query"]);
    assert_eq!(schema["required"], json!(["query"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_searches_one_account_and_the_user_hides_it_between_two_pages() {
    let server = ImapServer::start().await;
    let minutes = [(1, 420), (2, 410), (3, 400)];
    server.replace(
        "INBOX",
        minutes
            .map(|(uid, days_old)| ServerMessage::new(uid, "Minutes", days_old, true))
            .to_vec(),
    );
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader", "team"]).await;
    let accounts = core.list_accounts().await.unwrap();
    let id = |user: &str| {
        let mut accounts = accounts.iter();
        accounts
            .find(|account| account.email.starts_with(user))
            .unwrap()
            .id
    };
    let (reader, team) = (id("reader"), id("team"));
    let of = |answer: &Value| {
        let messages = answer["messages"].as_array().unwrap().iter();
        messages
            .map(|message| message["account_id"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };

    // Both accounts have the same mail.
    let both = search(&mut host, json!({ "query": "minutes", "limit": 2 })).await;
    let mut searched = of(&both);
    searched.sort_unstable();
    assert_eq!(searched, [reader, reader, team, team]);

    // Only the account that the agent names, on each page.
    let mut one = json!({ "query": "minutes", "limit": 2, "account_id": team });
    let first = search(&mut host, one.clone()).await;
    assert_eq!(of(&first), [team, team]);
    assert_eq!(first["sync"].as_array().unwrap().len(), 1);
    assert_eq!(first["sync"][0]["account_id"], team);
    one["cursor"] = first["next_cursor"].clone();
    let second = search(&mut host, one.clone()).await;
    assert_eq!(of(&second), [team]);
    assert!(!message_ids(&first).contains(&message_ids(&second)[0]));
    assert_eq!(second["next_cursor"], Value::Null);

    core.update_agent_access(move |access| access.hidden_accounts = [team].into())
        .await
        .unwrap();
    // The search of both goes on with the other account alone.
    let rest = search(
        &mut host,
        json!({ "query": "minutes", "limit": 2, "cursor": both["next_cursor"] }),
    )
    .await;
    assert_eq!(of(&rest), [reader]);
    assert!(!message_ids(&both).contains(&message_ids(&rest)[0]));
    assert_eq!(rest["next_cursor"], Value::Null);
    assert_eq!(rest["not_fully_searched"], json!([]));
    assert_eq!(rest["sync"].as_array().unwrap().len(), 1);
    assert!(!rest.to_string().contains("team@"), "{rest}");
    // A cursor from before opens nothing: the account is as one that isn't
    // there.
    let hidden = host
        .call("search_mail_server", one.clone())
        .await
        .unwrap_err();
    one["account_id"] = json!(9999);
    let missing = host.call("search_mail_server", one).await.unwrap_err();
    assert_eq!(hidden, missing);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_that_the_user_hides_between_two_pages_leaves_no_trace() {
    let server = ImapServer::start().await;
    for (folder, subject, newest) in [
        ("INBOX", "Minutes open", 400),
        ("Archive", "Minutes closed", 405),
    ] {
        let messages =
            (0..3).map(|at| ServerMessage::new(3 - at, subject, newest + i64::from(at) * 10, true));
        server.replace(folder, messages.collect());
    }
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader"]).await;
    let archive = folder_id(&core, host.account_id, "Archive").await;

    let mut page = json!({ "query": "minutes", "limit": 2 });
    let first = search(&mut host, page.clone()).await;
    assert_eq!(subjects(&first), ["Minutes open", "Minutes closed"]);
    page["cursor"] = first["next_cursor"].clone();
    assert!(page["cursor"].is_string());

    core.update_agent_access(move |access| access.hidden_folders = [archive].into())
        .await
        .unwrap();
    let second = search(&mut host, page).await;
    assert_eq!(subjects(&second), ["Minutes open", "Minutes open"]);
    assert_eq!(second["next_cursor"], Value::Null);
    assert_eq!(second["not_fully_searched"], json!([]));
    for trace in ["closed", "Archive"] {
        assert!(!second.to_string().contains(trace), "{second}");
    }
    // It is the rest of what a search that starts now finds.
    let now = search(&mut host, json!({ "query": "minutes" })).await;
    let mut expected = message_ids(&now);
    expected.retain(|id| !message_ids(&first).contains(id));
    assert_eq!(message_ids(&second), expected);
    assert_eq!(second["sync"], now["sync"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn each_cursor_goes_on_with_its_own_search_until_the_app_quits() {
    use flectar_mail_core::models::AgentOutcome::{Done, Failed};
    let server = ImapServer::start().await;
    let mail = (1..=8).map(|uid| {
        let subject = if uid % 2 == 0 { "Minutes" } else { "Report" };
        ServerMessage::new(uid, subject, 500 - i64::from(uid), true)
    });
    server.replace("INBOX", mail.collect());
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader"]).await;
    let page =
        |query: &str, cursor: &Value| json!({ "query": query, "limit": 2, "cursor": cursor });

    // Two searches at the same time, page by page.
    let minutes = search(&mut host, page("minutes", &Value::Null)).await;
    let reports = search(&mut host, page("report", &Value::Null)).await;
    let (of_minutes, of_reports) = (&minutes["next_cursor"], &reports["next_cursor"]);
    let more_minutes = search(&mut host, page("minutes", of_minutes)).await;
    let more_reports = search(&mut host, page("report", of_reports)).await;
    assert_eq!(subjects(&more_minutes), ["Minutes", "Minutes"]);
    assert_eq!(subjects(&more_reports), ["Report", "Report"]);
    // A cursor that was used gives the same messages again.
    let again = search(&mut host, page("minutes", of_minutes)).await;
    assert_eq!(message_ids(&again), message_ids(&more_minutes));
    assert!(
        message_ids(&minutes)
            .iter()
            .all(|id| !message_ids(&again).contains(id))
    );

    // One changed character, and the cursor of the other search.
    let mut changed = of_minutes.as_str().unwrap().to_owned();
    let last = changed.pop().unwrap();
    changed.push(if last == '0' { '1' } else { '0' });
    let unknown = host
        .call("search_mail_server", page("minutes", &json!(changed)))
        .await
        .unwrap_err();
    assert!(
        unknown.contains("Search again without a cursor"),
        "{unknown}"
    );
    let other = host
        .call("search_mail_server", page("minutes", of_reports))
        .await
        .unwrap_err();
    assert!(other.contains("from another search"), "{other}");

    // The app starts again. The agent hears what to do, and can do it.
    let next_run = tempfile::tempdir().unwrap();
    let mut host = ConnectedHost::connect(Arc::clone(&core), next_run.path()).await;
    let old = host
        .call("search_mail_server", page("minutes", of_minutes))
        .await
        .unwrap_err();
    assert_eq!(old, unknown);
    let anew = search(&mut host, page("minutes", &Value::Null)).await;
    assert_eq!(message_ids(&anew), message_ids(&minutes));

    assert_eq!(
        logged_searches(&core, &["minutes", "report"]).await,
        [
            (Done, 2),
            (Failed, 0),
            (Failed, 0),
            (Failed, 0),
            (Done, 2),
            (Done, 2),
            (Done, 2),
            (Done, 2),
            (Done, 2),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_eleventh_server_search_in_a_minute_tells_the_agent_to_wait() {
    use flectar_mail_core::models::AgentOutcome::{Done, Failed};
    let server = ImapServer::start().await;
    let profile = tempfile::tempdir().unwrap();
    let (core, mut host) = app_with(profile.path(), &server, &["reader"]).await;
    let query = json!({ "query": "invoice" });
    for _ in 0..10 {
        let found = search(&mut host, query.clone()).await;
        assert_eq!(subjects(&found), ["Old invoice"]);
    }
    let wait = host.call("search_mail_server", query).await.unwrap_err();
    assert!(wait.contains("10 times a minute"), "{wait}");
    assert!(wait.contains("Wait a minute, then try again"), "{wait}");

    let logged = logged_searches(&core, &["invoice"]).await;
    assert_eq!(logged[0], (Failed, 0));
    assert_eq!(logged[1..], [(Done, 1); 10]);
}
