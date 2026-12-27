use super::*;
use crate::accounts::credentials::{CredentialStoreHandle, DevelopmentFileCredentialStore};
use crate::config::Paths;
use crate::db::Db;
use crate::models::{
    AuthKind, ConnectionSecurity, MailConnectionSettings, MailHistory, MailProtocol, Provider,
};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// A message in the fake server's maildrop.
#[derive(Clone)]
struct Stored {
    uidl: String,
    raw: Vec<u8>,
}

/// A POP3 server whose maildrop and behavior tests change between sessions.
/// Every session's commands are recorded. Messages marked with DELE leave
/// the maildrop when their session ends with QUIT, and so do those retrieved
/// with RETR when the server announces EXPIRE 0.
struct Server {
    capabilities: Vec<&'static str>,
    maildrop: Vec<Stored>,
    /// How many of the oldest messages a session lists, as Gmail's server
    /// lists about 250 of the oldest it hasn't handed over yet.
    window: Option<usize>,
    /// Answer to PASS; `None` accepts the password.
    pass_reply: Option<&'static str>,
    /// UIDLs whose RETR is refused.
    refused: HashSet<String>,
    /// UIDLs whose DELE is refused.
    kept: HashSet<String>,
    /// The connection drops instead of answering this DELE of a session.
    drop_at_delete: Option<usize>,
    /// The connection drops instead of answering this RETR of a session.
    drop_at_retrieve: Option<usize>,
    /// The RETR of this UIDL is answered only once the test says so.
    held: Option<(String, Arc<tokio::sync::Notify>)>,
    /// How many RETR were followed by another command before their answer.
    asked_ahead: usize,
    sessions: Vec<Vec<String>>,
}

impl Server {
    fn new(maildrop: Vec<Stored>) -> Self {
        Self {
            capabilities: vec!["USER", "UIDL", "TOP", "PIPELINING", "RESP-CODES"],
            maildrop,
            window: None,
            pass_reply: None,
            refused: HashSet::new(),
            kept: HashSet::new(),
            drop_at_delete: None,
            drop_at_retrieve: None,
            held: None,
            asked_ahead: 0,
            sessions: Vec::new(),
        }
    }
}

type Shared = Arc<Mutex<Server>>;

fn message(id: &str, subject: &str, date: &str) -> Stored {
    Stored {
        uidl: format!("uidl-{id}"),
        raw: format!(
            "Message-ID: <{id}@example.com>\r\nFrom: Alice <alice@example.com>\r\n\
             To: Me <me@example.com>\r\nSubject: {subject}\r\nDate: {date}\r\n\
             Content-Type: text/plain\r\n\r\nHello about {subject}.\r\n.dotted line\r\n"
        )
        .into_bytes(),
    }
}

fn recent(id: &str, subject: &str) -> Stored {
    message(id, subject, &chrono::Utc::now().to_rfc2822())
}

/// A message written at `written` that its server took in at `received`, as
/// the Received field the server adds on top says.
fn delivered(
    id: &str,
    subject: &str,
    written: chrono::DateTime<chrono::Utc>,
    received: chrono::DateTime<chrono::Utc>,
) -> Stored {
    let mut stored = message(id, subject, &written.to_rfc2822());
    stored.raw = [
        format!(
            "Received: from mx.example.net by pop.example.com with LMTP;\r\n {}\r\n",
            received.to_rfc2822()
        )
        .into_bytes(),
        stored.raw,
    ]
    .concat();
    stored
}

fn hours_ago(hours: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::Utc::now() - chrono::Duration::hours(hours)
}

/// A server that keeps no mail once it's retrieved and lists only its
/// oldest `window` messages, as Gmail's does.
fn hand_over_oldest_first(fixture: &Fixture, window: usize) {
    let mut server = fixture.server.lock().unwrap();
    server.capabilities = vec!["USER", "UIDL", "TOP", "EXPIRE 0"];
    server.window = Some(window);
}

fn dot_stuffed(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for line in data.split_inclusive(|&byte| byte == b'\n') {
        if line.starts_with(b".") {
            out.push(b'.');
        }
        out.extend_from_slice(line);
    }
    out.extend_from_slice(b".\r\n");
    out
}

fn header_section(raw: &[u8]) -> Vec<u8> {
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map_or(raw.len(), |at| at + 4);
    raw[..end].to_vec()
}

async fn serve(server: Shared) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            session(tcp, server.clone()).await;
        }
    });
    port
}

async fn session(tcp: tokio::net::TcpStream, server: Shared) {
    let (read, mut write) = tcp.into_split();
    let mut reader = BufReader::new(read);
    let (maildrop, capabilities, pass_reply, refused, kept, drop_at_delete, drop_at_retrieve) = {
        let mut server = server.lock().unwrap();
        server.sessions.push(Vec::new());
        let listed = server.window.map_or(server.maildrop.len(), |window| {
            window.min(server.maildrop.len())
        });
        (
            server.maildrop[..listed].to_vec(),
            server.capabilities.clone(),
            server.pass_reply,
            server.refused.clone(),
            server.kept.clone(),
            server.drop_at_delete,
            server.drop_at_retrieve,
        )
    };
    let mut deleted = vec![false; maildrop.len()];
    let mut retrieved = vec![false; maildrop.len()];
    let expire_zero = capabilities.contains(&"EXPIRE 0");
    let mut deletes = 0;
    let mut retrieves = 0;
    write.write_all(b"+OK ready\r\n").await.unwrap();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
            return;
        }
        let line = line.trim_end().to_owned();
        server
            .lock()
            .unwrap()
            .sessions
            .last_mut()
            .unwrap()
            .push(line.clone());
        if line.starts_with("RETR") {
            // A client that asks ahead has sent its next command by now.
            let next = tokio::time::timeout(Duration::from_millis(20), reader.fill_buf()).await;
            let ahead = matches!(next, Ok(Ok(next)) if !next.is_empty());
            let held = {
                let mut server = server.lock().unwrap();
                server.asked_ahead += usize::from(ahead);
                server.held.clone()
            };
            let number = line.split(' ').nth(1).and_then(|word| word.parse().ok());
            if let Some((uidl, release)) = held
                && number.is_some_and(|number: usize| maildrop[number - 1].uidl == uidl)
            {
                release.notified().await;
            }
        }
        let mut words = line.split(' ');
        let command = words.next().unwrap_or_default().to_ascii_uppercase();
        let index = |word: Option<&str>| {
            word.and_then(|value| value.parse::<usize>().ok())
                .and_then(|value| value.checked_sub(1))
                .filter(|&index| index < maildrop.len())
        };
        let number = |word: Option<&str>| {
            index(word)
                .filter(|&index| !deleted[index])
                .map(|index| &maildrop[index])
        };
        let reply: Vec<u8> = match command.as_str() {
            "CAPA" => {
                let mut reply = String::from("+OK\r\n");
                for capability in &capabilities {
                    reply.push_str(capability);
                    reply.push_str("\r\n");
                }
                reply.push_str(".\r\n");
                reply.into_bytes()
            }
            "USER" => b"+OK\r\n".to_vec(),
            "PASS" => pass_reply.unwrap_or("+OK\r\n").as_bytes().to_vec(),
            "STAT" => {
                let sizes = maildrop.iter().zip(&deleted);
                let sizes = sizes.filter(|(_, deleted)| !**deleted);
                let sizes = sizes.map(|(message, _)| message.raw.len());
                format!("+OK {} {}\r\n", sizes.clone().count(), sizes.sum::<usize>()).into_bytes()
            }
            "UIDL" if line.contains(' ') => match index(words.next()) {
                Some(index) if !deleted[index] => {
                    format!("+OK {} {}\r\n", index + 1, maildrop[index].uidl).into_bytes()
                }
                _ => b"-ERR no such message\r\n".to_vec(),
            },
            "UIDL" => {
                let mut reply = String::from("+OK\r\n");
                for (index, message) in maildrop.iter().enumerate() {
                    if !deleted[index] {
                        reply.push_str(&format!("{} {}\r\n", index + 1, message.uidl));
                    }
                }
                reply.push_str(".\r\n");
                reply.into_bytes()
            }
            "LIST" => {
                let mut reply = String::from("+OK\r\n");
                for (index, message) in maildrop.iter().enumerate() {
                    if !deleted[index] {
                        reply.push_str(&format!("{} {}\r\n", index + 1, message.raw.len()));
                    }
                }
                reply.push_str(".\r\n");
                reply.into_bytes()
            }
            "TOP" if capabilities.contains(&"TOP") => match number(words.next()) {
                Some(message) => [
                    b"+OK\r\n".to_vec(),
                    dot_stuffed(&header_section(&message.raw)),
                ]
                .concat(),
                None => b"-ERR no such message\r\n".to_vec(),
            },
            "RETR" => match index(words.next()).filter(|&index| !deleted[index]) {
                Some(index) if refused.contains(&maildrop[index].uidl) => {
                    b"-ERR [SYS/TEMP] try later\r\n".to_vec()
                }
                Some(index) => {
                    retrieves += 1;
                    if drop_at_retrieve == Some(retrieves) {
                        return;
                    }
                    retrieved[index] = true;
                    [b"+OK\r\n".to_vec(), dot_stuffed(&maildrop[index].raw)].concat()
                }
                None => b"-ERR no such message\r\n".to_vec(),
            },
            "DELE" => match index(words.next()) {
                Some(index) if deleted[index] => b"-ERR message already deleted\r\n".to_vec(),
                Some(index) if kept.contains(&maildrop[index].uidl) => {
                    b"-ERR [SYS/PERM] message can't be deleted\r\n".to_vec()
                }
                Some(index) => {
                    deletes += 1;
                    if drop_at_delete == Some(deletes) {
                        return;
                    }
                    deleted[index] = true;
                    b"+OK marked\r\n".to_vec()
                }
                None => b"-ERR no such message\r\n".to_vec(),
            },
            "QUIT" => {
                {
                    let mut server = server.lock().unwrap();
                    // Tests add mail only between sessions, after what this
                    // one listed.
                    assert!(server.maildrop.len() >= deleted.len());
                    let mut index = 0;
                    server.maildrop.retain(|_| {
                        index += 1;
                        let listed = index - 1;
                        listed >= deleted.len()
                            || !(deleted[listed] || (expire_zero && retrieved[listed]))
                    });
                }
                let _ = write.write_all(b"+OK bye\r\n").await;
                return;
            }
            _ => b"-ERR unknown command\r\n".to_vec(),
        };
        if write.write_all(&reply).await.is_err() {
            return;
        }
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    config: AccountConfig,
    server: Shared,
    /// What the account's worker keeps between sessions.
    seen: Mutex<Seen>,
}

async fn fixture(maildrop: Vec<Stored>) -> Fixture {
    let server = Arc::new(Mutex::new(Server::new(maildrop)));
    let port = serve(server.clone()).await;
    let dir = tempfile::tempdir().unwrap();
    let credentials: CredentialStoreHandle = Arc::new(DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let ctx = SyncCtx::for_tests(
        Db::open(&dir.path().join("mail.db")).unwrap(),
        Db::open_calendar(&dir.path().join("calendar.db")).unwrap(),
        Arc::new(Paths::for_tests(dir.path())),
        credentials,
    );
    let mut settings = AccountSettings::new(MailConnectionSettings::new(
        ConnectionSecurity::None,
        ConnectionSecurity::None,
    ));
    settings.mail_history = MailHistory::All;
    let config = ctx
        .db
        .write(move |conn| {
            let account_id = repo::accounts::insert(
                conn,
                &repo::accounts::NewAccount {
                    email: "me@example.com",
                    display_name: Some("Me"),
                    avatar_url: None,
                    provider: Provider::Generic,
                    auth_kind: AuthKind::Password,
                    mail_protocol: MailProtocol::Pop3,
                    username: "me",
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: "",
                    incoming_host: "127.0.0.1",
                    incoming_port: port,
                    smtp_host: "127.0.0.1",
                    smtp_port: 587,
                },
                &settings,
            )?;
            Ok(repo::accounts::get_config(conn, account_id)?.unwrap())
        })
        .await
        .unwrap();
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "secret".into(),
    )
    .await
    .unwrap();
    Fixture {
        _dir: dir,
        ctx,
        config,
        server,
        seen: Mutex::new(Seen::default()),
    }
}

impl Fixture {
    async fn sync(&self) -> std::result::Result<Synced, Failure> {
        let mut seen = std::mem::take(&mut *self.seen.lock().unwrap());
        let synced = sync(&self.ctx, &self.config, &mut seen).await;
        *self.seen.lock().unwrap() = seen;
        synced
    }

    /// Start the account's worker again, as a new launch of the app does.
    fn restart(&self) {
        *self.seen.lock().unwrap() = Seen::default();
    }

    async fn queued_notifications(&self) -> i64 {
        self.ctx
            .db
            .read(|conn| {
                Ok(
                    conn.query_row("SELECT COUNT(*) FROM notification_outbox", [], |row| {
                        row.get::<_, i64>(0)
                    })?,
                )
            })
            .await
            .unwrap()
    }

    /// Date the account's addition `hours` back.
    async fn added_hours_ago(&self, hours: i64) {
        let account_id = self.config.id;
        let at = hours_ago(hours).timestamp_millis();
        self.ctx
            .db
            .write(move |conn| {
                conn.execute(
                    "UPDATE accounts SET created_at = ?2 WHERE id = ?1",
                    rusqlite::params![account_id, at],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    /// A rule that archives new mail whose subject starts with "Report:".
    async fn archive_reports(&self) {
        use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
        self.ctx
            .db
            .write(|conn| {
                repo::rules::save(
                    conn,
                    &MailRule {
                        id: 0,
                        account_id: None,
                        name: "Reports".into(),
                        enabled: true,
                        match_all: true,
                        conditions: vec![RuleCondition {
                            field: RuleField::Subject,
                            header: String::new(),
                            op: RuleOp::StartsWith,
                            value: "report:".into(),
                            negate: false,
                        }],
                        actions: vec![RuleAction::Archive],
                        stop: false,
                    },
                    0,
                )
            })
            .await
            .unwrap();
    }

    /// Archived subjects, in the order they arrived.
    async fn archived(&self) -> Vec<String> {
        self.ctx
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT m.subject FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE f.role = 'archive' ORDER BY m.id",
                )?;
                Ok(statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .unwrap()
    }

    fn last_session(&self) -> Vec<String> {
        self.server.lock().unwrap().sessions.last().unwrap().clone()
    }

    fn retrieved(&self) -> Vec<String> {
        self.last_session()
            .into_iter()
            .filter(|command| command.starts_with("RETR"))
            .collect()
    }

    /// Inbox subjects, oldest first.
    async fn inbox(&self) -> Vec<String> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| {
                let mut statement = conn.prepare(
                    "SELECT m.subject FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.account_id = ?1 AND f.role = 'inbox' ORDER BY m.id",
                )?;
                Ok(statement
                    .query_map([account_id], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .unwrap()
    }

    async fn known(&self) -> HashMap<String, KnownUidl> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| repo::pop3::known_uidls(conn, account_id))
            .await
            .unwrap()
    }

    /// The Sent copy of the message `recent("self", ...)` delivers.
    async fn sent_to_self(&self) -> i64 {
        let account_id = self.config.id;
        let original = self._dir.path().join("sent-to-self.eml");
        tokio::fs::write(&original, recent("self", "Note to self").raw)
            .await
            .unwrap();
        let original = original.to_string_lossy().into_owned();
        self.ctx
            .db
            .write(move |conn| {
                let sent = repo::folders::by_role(conn, account_id, roles::SENT)?.unwrap();
                let thread = conn.query_row(
                    "INSERT INTO threads (account_id, subject_norm, last_message_at)
                     VALUES (?1, 'note to self', 1) RETURNING id",
                    [account_id],
                    |row| row.get::<_, i64>(0),
                )?;
                Ok(conn.query_row(
                    "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
                       from_addr, date, is_read, is_outgoing, raw_path)
                     VALUES (?1, ?2, ?3, 'self@example.com', 'Note to self', 'me@example.com',
                             1, 1, 1, ?4)
                     RETURNING id",
                    rusqlite::params![thread, account_id, sent.id, original],
                    |row| row.get::<_, i64>(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// The UIDLs left on the server.
    fn maildrop(&self) -> Vec<String> {
        let server = self.server.lock().unwrap();
        server
            .maildrop
            .iter()
            .map(|message| message.uidl.clone())
            .collect()
    }

    /// The last session's DELE commands, in order.
    fn removed(&self) -> Vec<String> {
        self.last_session()
            .into_iter()
            .filter(|command| command.starts_with("DELE"))
            .collect()
    }

    async fn message_id(&self, subject: &str) -> i64 {
        let account_id = self.config.id;
        let subject = subject.to_owned();
        self.ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT id FROM messages WHERE account_id = ?1 AND subject = ?2",
                    rusqlite::params![account_id, subject],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap()
    }

    /// Delete a message the way emptying the Trash does.
    async fn delete_here(&self, subject: &str) {
        let message_id = self.message_id(subject).await;
        crate::sync::finish_permanent_delete(&self.ctx, Some(message_id))
            .await
            .unwrap();
    }

    async fn original(&self, subject: &str) -> String {
        let message_id = self.message_id(subject).await;
        self.ctx
            .db
            .read(move |conn| Ok(repo::messages::get_row(conn, message_id)?.unwrap().raw_path))
            .await
            .unwrap()
            .unwrap()
    }

    async fn originals(&self) -> Vec<std::path::PathBuf> {
        let mut found = Vec::new();
        if let Ok(mut entries) = tokio::fs::read_dir(self.ctx.paths.mail_dir(self.config.id)).await
        {
            while let Some(entry) = entries.next_entry().await.unwrap() {
                if entry.file_type().await.unwrap().is_file() {
                    found.push(entry.path());
                }
            }
        }
        found
    }

    /// What the mail folder keeps beside its mail: files being written, and
    /// the notes of originals written ahead of their transactions.
    async fn scratch(&self) -> Vec<std::ffi::OsString> {
        let scratch = self.ctx.paths.mail_dir(self.config.id).join("tmp");
        let mut found = Vec::new();
        if let Ok(mut entries) = tokio::fs::read_dir(scratch).await {
            while let Some(entry) = entries.next_entry().await.unwrap() {
                found.push(entry.file_name());
            }
        }
        found
    }
}

#[tokio::test]
async fn new_mail_is_downloaded_once_and_the_session_ends_with_quit() {
    let fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.inbox().await, ["Second", "First"]);
    assert_eq!(fixture.retrieved(), ["RETR 2", "RETR 1"]);
    assert_eq!(fixture.last_session().last().unwrap(), "QUIT");
    assert_eq!(fixture.originals().await.len(), 2);
    // Each is part of the account, so no note of them stays.
    assert!(fixture.scratch().await.is_empty());

    let account_id = fixture.config.id;
    let unread: i64 = fixture
        .ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE account_id = ?1 AND is_read = 0",
                [account_id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(unread, 2);

    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert!(fixture.retrieved().is_empty());
    assert_eq!(fixture.inbox().await.len(), 2);
}

#[tokio::test]
async fn a_message_downloaded_but_never_committed_is_imported_once_later() {
    let fixture = fixture(vec![recent("a", "Lost commit")]).await;
    fixture.sync().await.unwrap();
    // The state a stop between the file write and the commit leaves.
    let account_id = fixture.config.id;
    fixture
        .ctx
        .db
        .write(move |conn| {
            conn.execute("DELETE FROM pop3_uidls WHERE account_id = ?1", [account_id])?;
            let id: i64 = conn.query_row(
                "SELECT id FROM messages WHERE account_id = ?1",
                [account_id],
                |row| row.get(0),
            )?;
            repo::messages::delete(conn, id)
        })
        .await
        .unwrap();
    fixture.restart();
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Lost commit"]);
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Lost commit"]);
}

#[tokio::test]
async fn many_messages_come_in_groups_asked_for_ahead() {
    let count = GROUP_MESSAGES * 2 + 5;
    let mut mail: Vec<Stored> = (0..count)
        .map(|index| recent(&index.to_string(), &format!("Number {index}")))
        .collect();
    // Dot-stuffed, larger than a group, and one the account has twice.
    mail[3]
        .raw
        .extend(b".a line\r\n".repeat(GROUP_BYTES as usize / 8));
    mail[9].raw = mail[10].raw.clone();
    let fixture = fixture(mail.clone()).await;
    fixture
        .server
        .lock()
        .unwrap()
        .refused
        .insert("uidl-20".into());
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert!(fixture.server.lock().unwrap().asked_ahead > GROUP_MESSAGES);
    // Newest first, each once, and what one group didn't get is not lost.
    let expected: Vec<String> = (1..=count)
        .rev()
        .map(|number| format!("RETR {number}"))
        .collect();
    assert_eq!(fixture.retrieved(), expected);
    let subjects: Vec<String> = (0..count)
        .rev()
        .filter(|index| ![9, 20].contains(index))
        .map(|index| format!("Number {index}"))
        .collect();
    assert_eq!(fixture.inbox().await, subjects);
    let mut originals = Vec::new();
    for path in fixture.originals().await {
        originals.push(std::fs::read(path).unwrap());
    }
    originals.sort();
    let mut sent: Vec<Vec<u8>> = mail
        .iter()
        .enumerate()
        .filter(|(index, _)| ![9, 20].contains(index))
        .map(|(_, message)| message.raw.clone())
        .collect();
    sent.sort();
    assert!(originals == sent);
    assert!(fixture.scratch().await.is_empty());
    let known = fixture.known().await;
    assert_eq!(known["uidl-9"].state, UidlState::Matched);
    assert_eq!(known["uidl-20"].state, UidlState::Failed);
}

#[tokio::test]
async fn a_server_without_pipelining_is_asked_for_one_message_at_a_time() {
    let fixture = fixture((0..5).map(|id| recent(&id.to_string(), "Mail")).collect()).await;
    fixture.server.lock().unwrap().capabilities = vec!["USER", "UIDL", "TOP"];
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.inbox().await.len(), 5);
    assert_eq!(fixture.server.lock().unwrap().asked_ahead, 0);
}

#[tokio::test]
async fn new_mail_does_not_wait_for_a_large_message_behind_it() {
    let fixture = fixture(vec![recent("a", "Backlog")]).await;
    fixture.sync().await.unwrap();
    let mut large = recent("b", "Large");
    large
        .raw
        .extend(b"A line.\r\n".repeat(LARGE_MESSAGE as usize / 8));
    assert!((large.raw.len() as u64) < GROUP_BYTES);
    let release = Arc::new(tokio::sync::Notify::new());
    {
        let mut server = fixture.server.lock().unwrap();
        server.maildrop.extend([large, recent("c", "Small")]);
        server.held = Some(("uidl-b".into(), release.clone()));
    }
    let (synced, shown) = tokio::join!(fixture.sync(), async {
        let shown = tokio::time::timeout(Duration::from_secs(10), async {
            while fixture.inbox().await != ["Backlog", "Small"] {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        release.notify_one();
        shown
    });
    assert!(shown.is_ok());
    assert!(matches!(synced, Ok(Synced::Complete)));
    assert_eq!(fixture.inbox().await, ["Backlog", "Small", "Large"]);
}

#[tokio::test]
async fn what_arrived_before_the_connection_dropped_is_kept() {
    let mail = (0..40).map(|id| recent(&id.to_string(), "Mail")).collect();
    let fixture = fixture(mail).await;
    fixture.server.lock().unwrap().drop_at_retrieve = Some(36);
    assert!(fixture.sync().await.is_err());
    assert_eq!(fixture.inbox().await.len(), 35);
    assert_eq!(fixture.originals().await.len(), 35);
    let session = fixture.last_session();
    assert!(!session.iter().any(|command| command == "QUIT"));

    fixture.server.lock().unwrap().drop_at_retrieve = None;
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.retrieved().len(), 5);
    assert_eq!(fixture.inbox().await.len(), 40);
}

#[tokio::test]
async fn one_message_the_store_refuses_does_not_hold_up_its_group() {
    let mail = (0..6)
        .map(|id| recent(&id.to_string(), &format!("Number {id}")))
        .collect();
    let fixture = fixture(mail).await;
    fixture
        .ctx
        .db
        .write(|conn| {
            Ok(conn.execute_batch(
                "CREATE TRIGGER refuse BEFORE INSERT ON messages WHEN new.subject = 'Number 2'
                 BEGIN SELECT RAISE(ABORT, 'refused'); END",
            )?)
        })
        .await
        .unwrap();
    assert!(fixture.sync().await.is_err());
    // Those before it are here, with their files and no others.
    assert_eq!(fixture.inbox().await, ["Number 5", "Number 4", "Number 3"]);
    assert_eq!(fixture.originals().await.len(), 3);
    assert!(fixture.scratch().await.is_empty());
}

#[tokio::test]
async fn an_unchanged_mailbox_is_not_listed_again() {
    let mut fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    let listed = |fixture: &Fixture| fixture.last_session().iter().any(|line| line == "LIST");
    fixture.sync().await.unwrap();
    assert!(listed(&fixture));
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert!(!listed(&fixture));
    assert_eq!(fixture.last_session().last().unwrap(), "QUIT");

    // Mail that came in place of another of the same size.
    let twin = recent("c", "Second");
    fixture.server.lock().unwrap().maildrop[1] = twin;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 2"]);
    fixture.sync().await.unwrap();
    assert!(!listed(&fixture));

    // A setting that decides what to do there, and what it then finds due.
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDeleted;
    fixture.sync().await.unwrap();
    assert!(listed(&fixture));
    fixture.sync().await.unwrap();
    assert!(!listed(&fixture));
    fixture.delete_here("First").await;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.removed(), ["DELE 1"]);
    // Its numbers are from before that.
    fixture.sync().await.unwrap();
    assert!(listed(&fixture));

    // A message to be tried again, once it is time.
    {
        let mut server = fixture.server.lock().unwrap();
        server.maildrop.push(recent("d", "Refused"));
        server.refused.insert("uidl-d".into());
    }
    fixture.sync().await.unwrap();
    fixture.sync().await.unwrap();
    assert!(!listed(&fixture));
    fixture
        .ctx
        .db
        .write(|conn| {
            Ok(conn.execute(
                "UPDATE pop3_uidls SET retry_at = 1 WHERE state = 'failed'",
                [],
            )?)
        })
        .await
        .unwrap();
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 2"]);
}

#[tokio::test]
async fn a_server_that_keeps_no_mail_is_always_listed() {
    let fixture = fixture(vec![recent("a", "First")]).await;
    hand_over_oldest_first(&fixture, 250);
    for _ in 0..3 {
        fixture.sync().await.unwrap();
        assert!(fixture.last_session().iter().any(|line| line == "LIST"));
    }
}

#[tokio::test]
async fn renumbered_vanishing_and_returning_messages_are_never_fetched_twice() {
    let (a, b, c) = (recent("a", "A"), recent("b", "B"), recent("c", "C"));
    let fixture = fixture(vec![a.clone(), b.clone(), c.clone()]).await;
    fixture.sync().await.unwrap();

    // Another client deleted A, so everything moved up one number.
    let d = recent("d", "D");
    fixture.server.lock().unwrap().maildrop = vec![b.clone(), c.clone(), d.clone()];
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 3"]);
    let known = fixture.known().await;
    assert!(known["uidl-a"].missing_since.is_some());
    assert!(known["uidl-b"].missing_since.is_none());

    fixture.server.lock().unwrap().maildrop = vec![b, c, d, a];
    fixture.sync().await.unwrap();
    assert!(fixture.retrieved().is_empty());
    assert!(fixture.known().await["uidl-a"].missing_since.is_none());
    assert_eq!(fixture.inbox().await.len(), 4);
}

#[tokio::test]
async fn a_repeated_uidl_downloads_only_its_newest_message() {
    let mut twin = recent("twin-new", "Newer");
    twin.uidl = "uidl-twin".into();
    let mut older = recent("twin-old", "Older");
    older.uidl = "uidl-twin".into();
    let fixture = fixture(vec![older, twin]).await;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 2"]);
    assert_eq!(fixture.inbox().await, ["Newer"]);
}

#[tokio::test]
async fn mail_sent_to_yourself_stays_in_sent() {
    let fixture = fixture(vec![recent("self", "Note to self")]).await;
    let account_id = fixture.config.id;
    let sent_id = fixture.sent_to_self().await;
    fixture.sync().await.unwrap();
    assert!(fixture.inbox().await.is_empty());
    let (known, downloaded_as) = fixture
        .ctx
        .db
        .read(move |conn| {
            Ok((
                repo::pop3::known_uidls(conn, account_id)?,
                repo::pop3::uidl_of_message(conn, sent_id)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(known["uidl-self"].state, UidlState::Matched);
    // The downloaded copy was not kept beside the existing one, so the Sent
    // copy can't be restored from it.
    assert!(fixture.originals().await.is_empty());
    assert!(fixture.scratch().await.is_empty());
    assert_eq!(downloaded_as, None);
}

#[tokio::test]
async fn the_mail_history_skips_old_mail_without_retrieving_it() {
    let old = message("old", "Old", "Mon, 01 Jan 2018 10:00:00 +0000");
    let mut fixture = fixture(vec![old, recent("new", "New")]).await;
    fixture.config.settings.mail_history = MailHistory::SixMonths;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["New"]);
    let session = fixture.last_session();
    assert!(session.iter().any(|command| command == "TOP 1 0"));
    assert_eq!(fixture.retrieved(), ["RETR 2"]);
    let known = fixture.known().await;
    assert_eq!(known["uidl-old"].state, UidlState::Skipped);

    // Widening the history brings it in, without reading its date again.
    fixture.config.settings.mail_history = MailHistory::All;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 1"]);
    assert!(
        !fixture
            .last_session()
            .iter()
            .any(|command| command.starts_with("TOP"))
    );
    assert_eq!(fixture.inbox().await, ["New", "Old"]);
}

/// A session gets the mail of the stored mail history, also when the settings
/// sent to the worker are older.
#[tokio::test]
async fn a_session_uses_the_stored_mail_history() {
    let mut fixture = fixture(vec![
        message("old", "Old", "Mon, 06 Jan 2020 10:00:00 +0000"),
        recent("new", "New"),
    ])
    .await;
    // The store has the whole history (see `fixture`).
    fixture.config.settings.mail_history = MailHistory::OneMonth;
    let (_commands, commands) = mpsc::channel(1);
    let (_reads, reads) = mpsc::channel(1);
    let (_restores, restores) = mpsc::channel(1);
    let (_settings, settings_rx) = watch::channel(fixture.config.settings.clone());
    let mut events = fixture.ctx.bus.subscribe();
    let worker = tokio::spawn(run(
        fixture.ctx.clone(),
        fixture.config.clone(),
        Inputs {
            commands,
            reads,
            restores,
            settings: settings_rx,
        },
    ));
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let CoreEvent::NetworkState { online: true } = events.recv().await.unwrap() {
                break;
            }
        }
    })
    .await
    .expect("the first session didn't end");
    worker.abort();
    let first = fixture.server.lock().unwrap().sessions[0].clone();
    let retrieved = first
        .iter()
        .filter(|command| command.starts_with("RETR"))
        .collect::<Vec<_>>();
    assert_eq!(retrieved, ["RETR 2", "RETR 1"]);
}

#[tokio::test]
async fn without_top_the_mail_history_cannot_apply() {
    let old = message("old", "Old", "Mon, 01 Jan 2018 10:00:00 +0000");
    let mut fixture = fixture(vec![old, recent("new", "New")]).await;
    fixture.server.lock().unwrap().capabilities = vec!["USER", "UIDL"];
    fixture.config.settings.mail_history = MailHistory::SixMonths;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 2", "RETR 1"]);
    assert_eq!(fixture.inbox().await.len(), 2);
}

#[tokio::test]
async fn a_server_that_keeps_no_mail_hands_over_old_mail_too() {
    // Mail left on such a server would stay first in its listing for good,
    // and the new mail behind it would never arrive (#1282).
    let old = |name: &str| message(name, name, "Mon, 01 Jan 2018 10:00:00 +0000");
    let mut fixture = fixture(vec![
        old("First"),
        old("Second"),
        old("Third"),
        recent("new", "New"),
    ])
    .await;
    hand_over_oldest_first(&fixture, 2);
    fixture.config.settings.mail_history = MailHistory::SixMonths;
    fixture.sync().await.unwrap();
    // No header section is read to date mail the history can't leave.
    assert!(
        !fixture
            .last_session()
            .iter()
            .any(|command| command.starts_with("TOP"))
    );
    assert_eq!(fixture.retrieved(), ["RETR 2", "RETR 1"]);
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 2", "RETR 1"]);
    assert_eq!(fixture.inbox().await, ["Second", "First", "New", "Third"]);
    assert!(fixture.maildrop().is_empty());
}

#[tokio::test]
async fn mail_skipped_before_arrives_once_the_server_keeps_no_mail() {
    let old = message("old", "Old", "Mon, 01 Jan 2018 10:00:00 +0000");
    let mut fixture = fixture(vec![old, recent("new", "New")]).await;
    fixture.config.settings.mail_history = MailHistory::SixMonths;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.known().await["uidl-old"].state, UidlState::Skipped);

    // Earlier versions skipped old mail on servers that keep none too, so
    // accounts carry such mail over.
    fixture.server.lock().unwrap().capabilities = vec!["USER", "UIDL", "TOP", "EXPIRE 0"];
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 1"]);
    assert_eq!(fixture.inbox().await, ["New", "Old"]);
}

#[tokio::test]
async fn mail_from_before_the_account_stays_history_when_it_comes_late() {
    let fixture = fixture(vec![
        message("older", "Older", "Mon, 01 Jan 2018 10:00:00 +0000"),
        delivered("report", "Report: yesterday", hours_ago(21), hours_ago(20)),
        delivered("note", "Yesterday", hours_ago(19), hours_ago(19)),
    ])
    .await;
    hand_over_oldest_first(&fixture, 1);
    fixture.archive_reports().await;
    // The first complete download gets only the oldest message.
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Older"]);

    // The rest reached the server before the account was added, so it's
    // history whenever the server hands it over. Rules leave it alone and
    // it stays silent.
    fixture.sync().await.unwrap();
    fixture.sync().await.unwrap();
    assert_eq!(
        fixture.inbox().await,
        ["Older", "Report: yesterday", "Yesterday"]
    );
    assert!(fixture.archived().await.is_empty());
    assert_eq!(fixture.queued_notifications().await, 0);

    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("fresh", "Fresh"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.queued_notifications().await, 1);
}

#[tokio::test]
async fn mail_from_while_the_app_was_closed_stays_silent_when_it_comes_late() {
    let fixture = fixture(Vec::new()).await;
    fixture.added_hours_ago(5).await;
    hand_over_oldest_first(&fixture, 1);
    fixture.archive_reports().await;
    fixture.sync().await.unwrap();

    fixture.restart();
    {
        let mut server = fixture.server.lock().unwrap();
        server.maildrop.push(delivered(
            "report",
            "Report: while closed",
            hours_ago(2),
            hours_ago(2),
        ));
        server.maildrop.push(delivered(
            "note",
            "While closed",
            hours_ago(1),
            hours_ago(1),
        ));
    }
    fixture.sync().await.unwrap();
    fixture.sync().await.unwrap();
    // Rules sort it as new mail, and it stays silent, however long the
    // server took to hand it over.
    assert_eq!(fixture.inbox().await, ["While closed"]);
    assert_eq!(fixture.archived().await, ["Report: while closed"]);
    assert_eq!(fixture.queued_notifications().await, 0);

    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("fresh", "Fresh"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.queued_notifications().await, 1);
}

#[tokio::test]
async fn the_servers_received_field_dates_arrivals_before_the_message_date() {
    let fixture = fixture(Vec::new()).await;
    fixture.archive_reports().await;
    fixture.sync().await.unwrap();
    {
        let mut server = fixture.server.lock().unwrap();
        // Written before the account was added, delivered since.
        server.maildrop.push(delivered(
            "late",
            "Report: late",
            hours_ago(30),
            hours_ago(0),
        ));
        // Delivered before the account was added, whatever its date says.
        server.maildrop.push(delivered(
            "misdated",
            "Report: misdated",
            hours_ago(0),
            hours_ago(30),
        ));
    }
    fixture.sync().await.unwrap();
    assert_eq!(fixture.archived().await, ["Report: late"]);
    assert_eq!(fixture.inbox().await, ["Report: misdated"]);
}

#[tokio::test]
async fn mail_a_dropped_session_left_on_a_server_that_keeps_no_mail_comes_again() {
    // Such a server lets go of what a session retrieved only at QUIT, and
    // Gmail lists the oldest mail it holds first, so mail left there would
    // hold up the rest.
    let fixture = fixture(vec![
        recent("a", "First"),
        recent("b", "Second"),
        recent("c", "Third"),
    ])
    .await;
    hand_over_oldest_first(&fixture, 2);
    fixture.server.lock().unwrap().drop_at_retrieve = Some(2);
    assert!(fixture.sync().await.is_err());
    assert_eq!(fixture.inbox().await, ["Second"]);
    assert_eq!(fixture.maildrop().len(), 3);

    fixture.server.lock().unwrap().drop_at_retrieve = None;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 2", "RETR 1"]);
    fixture.sync().await.unwrap();
    assert_eq!(fixture.retrieved(), ["RETR 1"]);
    // Nothing arrived twice.
    assert_eq!(fixture.inbox().await, ["Second", "First", "Third"]);
    assert!(fixture.maildrop().is_empty());
}

#[tokio::test]
async fn mail_listed_again_after_quit_is_never_downloaded_twice() {
    // Gmail's recent mode lists the last 30 days of mail, retrieved or not.
    let recent_mode = fixture(vec![recent("a", "First")]).await;
    hand_over_oldest_first(&recent_mode, 250);
    recent_mode.sync().await.unwrap();
    assert!(recent_mode.maildrop().is_empty());
    recent_mode
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("a", "First"));
    recent_mode.sync().await.unwrap();
    assert!(recent_mode.retrieved().is_empty());

    // Nor is mail a dropped session left on a server that keeps it.
    let keeping = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    keeping.server.lock().unwrap().drop_at_retrieve = Some(2);
    assert!(keeping.sync().await.is_err());
    keeping.server.lock().unwrap().drop_at_retrieve = None;
    keeping.sync().await.unwrap();
    assert_eq!(keeping.retrieved(), ["RETR 1"]);
    assert_eq!(keeping.inbox().await, ["Second", "First"]);
}

#[test]
fn news_follows_when_mail_reached_the_server() {
    let history = News::default();
    assert!(!history.arrival(Some(5)) && !history.live(None));
    let caught_up = News {
        arrival_since: Some(10),
        live_since: None,
    };
    assert!(caught_up.arrival(Some(10)) && caught_up.arrival(None));
    assert!(!caught_up.arrival(Some(9)) && !caught_up.live(Some(50)));
    let followed = News {
        arrival_since: Some(10),
        live_since: Some(20),
    };
    assert!(followed.live(Some(20)) && followed.live(None));
    assert!(followed.arrival(Some(15)) && !followed.live(Some(15)));
    assert!(!followed.live(Some(5)));
}

#[tokio::test]
async fn a_busy_mailbox_and_a_login_delay_are_retried_quietly() {
    let fixture = fixture(vec![recent("a", "A")]).await;
    for reply in ["-ERR [IN-USE] locked\r\n", "-ERR [LOGIN-DELAY] wait\r\n"] {
        fixture.server.lock().unwrap().pass_reply = Some(reply);
        assert!(
            matches!(fixture.sync().await, Err(Failure::Busy(..))),
            "{reply}"
        );
    }
    fixture.server.lock().unwrap().pass_reply = Some("-ERR [AUTH] wrong\r\n");
    assert!(matches!(fixture.sync().await, Err(Failure::Credentials(_))));
    fixture.server.lock().unwrap().pass_reply = Some("-ERR no\r\n");
    assert!(matches!(fixture.sync().await, Err(Failure::Unexplained(_))));
}

/// Account setup reads it to say what to do.
#[tokio::test]
async fn googles_request_for_an_app_password_is_kept() {
    let fixture = fixture(vec![recent("a", "A")]).await;
    fixture.server.lock().unwrap().pass_reply = Some(
        "-ERR [AUTH] Application-specific password required: https://support.google.com/accounts/answer/185833\r\n",
    );
    let failure = fixture.sync().await.unwrap_err().into_error();
    assert!(
        matches!(&failure, CoreError::Auth(answer)
            if answer.contains("Application-specific password required: https://support.google.com/accounts/answer/185833")),
        "{failure:?}"
    );
}

#[tokio::test]
async fn too_many_connections_waits_and_is_never_the_password() {
    let fixture = fixture(vec![recent("a", "A")]).await;
    for (reply, kind) in [
        // Dovecot 2.3, and a server that gives no code at all.
        (
            "-ERR [SYS/TEMP] Maximum number of connections from user+IP exceeded (mail_max_userip_connections=10)\r\n",
            LimitKind::Connections,
        ),
        (
            "-ERR Too many connections, try again later\r\n",
            LimitKind::Connections,
        ),
        ("-ERR Rate limit hit\r\n", LimitKind::Requests),
    ] {
        fixture.server.lock().unwrap().pass_reply = Some(reply);
        match fixture.sync().await {
            Err(Failure::Busy(_, found)) => assert_eq!(found, kind, "{reply}"),
            other => panic!("{reply}: {other:?}"),
        }
    }
    // A refused password stays one, whatever else it says.
    fixture.server.lock().unwrap().pass_reply = Some("-ERR [AUTH] Too many connections\r\n");
    assert!(matches!(fixture.sync().await, Err(Failure::Credentials(_))));
}

#[tokio::test]
async fn the_server_login_delay_postpones_the_next_sign_in() {
    let fixture = fixture(vec![recent("a", "A")]).await;
    fixture.server.lock().unwrap().capabilities = vec!["USER", "UIDL", "TOP", "LOGIN-DELAY 900"];
    fixture.sync().await.unwrap();
    let sessions = fixture.server.lock().unwrap().sessions.len();
    assert!(matches!(fixture.sync().await, Ok(Synced::NotBefore(_))));
    assert_eq!(fixture.server.lock().unwrap().sessions.len(), sessions);
}

/// The network's return keeps to it as well.
#[tokio::test]
async fn the_networks_return_waits_for_the_server_login_delay() {
    use crate::sync::outage::{settle_with, until};
    let fixture = fixture(vec![recent("a", "A")]).await;
    fixture.server.lock().unwrap().capabilities = vec!["USER", "UIDL", "TOP", "LOGIN-DELAY 900"];
    let mut events = fixture.ctx.bus.subscribe();
    let (commands, commands_rx) = mpsc::channel(8);
    let (_reads, reads) = mpsc::channel(1);
    let (_restores, restores) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(fixture.config.settings.clone());
    let inputs = Inputs {
        commands: commands_rx,
        reads,
        restores,
        settings,
    };
    let worker = tokio::spawn(run(fixture.ctx.clone(), fixture.config.clone(), inputs));
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Ok(CoreEvent::NetworkState { online: true }) = events.recv().await {
                return;
            }
        }
    })
    .await
    .expect("a first check");
    let checks = || fixture.server.lock().unwrap().sessions.len();
    let before = checks();
    tokio::time::pause();
    settle_with(&fixture.ctx.db).await;
    while events.try_recv().is_ok() {}
    commands.try_send(SyncCmd::NetworkBack).unwrap();
    // The worker takes the word.
    until(|| commands.capacity() == commands.max_capacity()).await;
    settle_with(&fixture.ctx.db).await;
    tokio::time::advance(Duration::from_secs(10)).await;
    settle_with(&fixture.ctx.db).await;
    assert_eq!(checks(), before);
    // It didn't begin a check that ends at once.
    assert!(events.try_recv().is_err());
    worker.abort();
}

#[tokio::test]
async fn a_refused_message_is_retried_later_and_the_rest_still_arrive() {
    let fixture = fixture(vec![recent("a", "A"), recent("b", "B")]).await;
    fixture.server.lock().unwrap().refused = HashSet::from(["uidl-b".to_owned()]);
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.inbox().await, ["A"]);
    assert_eq!(fixture.last_session().last().unwrap(), "QUIT");
    let known = fixture.known().await;
    assert_eq!(known["uidl-b"].state, UidlState::Failed);
    assert!(known["uidl-b"].retry_at.is_some_and(|at| at > now_ms()));
    // Not due yet.
    fixture.server.lock().unwrap().refused.clear();
    fixture.sync().await.unwrap();
    assert!(fixture.retrieved().is_empty());
}

#[tokio::test]
async fn a_certificate_for_other_names_is_reported_for_pop3() {
    let fixture = fixture(Vec::new()).await;
    let certificate = crate::net::tls::PresentedCertificate {
        sha256: "a".repeat(64),
        names: vec!["*.provider.example".into()],
        organization: None,
        issuer: "Provider CA".into(),
        not_before: None,
        not_after: None,
        path: Vec::new(),
        anchor: crate::net::tls::PathAnchor::NotFound,
    };
    let error = failure(
        &fixture.config,
        pop3::Error::CertificateName(Box::new(crate::net::tls::NameMismatch {
            certificate: certificate.clone(),
            expected: "127.0.0.1".into(),
            changed: true,
        })),
    )
    .into_error();
    let CoreError::CertificateNameMismatch(mismatch) = error else {
        panic!("{error}");
    };
    assert_eq!(
        *mismatch,
        crate::net::tls::CertificateMismatch {
            protocol: "POP3",
            host: "127.0.0.1".into(),
            port: fixture.config.incoming_port,
            certificate,
            changed: true,
        }
    );
}

#[tokio::test]
async fn expire_zero_with_a_failing_write_sends_no_quit() {
    let fixture = fixture(vec![recent("a", "A")]).await;
    fixture.server.lock().unwrap().capabilities = vec!["USER", "UIDL", "TOP", "EXPIRE 0"];
    // A file where the mail folder should be makes every write fail.
    let mail_dir = fixture.ctx.paths.mail_dir(fixture.config.id);
    tokio::fs::create_dir_all(mail_dir.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&mail_dir, b"in the way").await.unwrap();
    assert!(matches!(fixture.sync().await, Err(Failure::Other(_))));
    let session = fixture.last_session();
    assert!(session.iter().any(|command| command == "RETR 1"));
    assert!(!session.iter().any(|command| command == "QUIT"));
    assert!(fixture.inbox().await.is_empty());
    assert!(fixture.known().await.is_empty());
}

#[tokio::test]
async fn only_mail_after_the_first_download_notifies() {
    let fixture = fixture(vec![recent("a", "Backlog")]).await;
    let mut events = fixture.ctx.bus.subscribe();
    fixture.sync().await.unwrap();
    assert_eq!(fixture.queued_notifications().await, 0);

    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("b", "Fresh"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.queued_notifications().await, 1);
    let mut new_mail = false;
    while let Ok(event) = events.try_recv() {
        new_mail |= matches!(event, CoreEvent::MailNew { .. });
    }
    assert!(new_mail);
}

#[tokio::test]
async fn mail_that_came_while_the_app_was_closed_stays_silent() {
    let fixture = fixture(vec![recent("a", "Backlog")]).await;
    fixture.sync().await.unwrap();

    fixture.restart();
    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("b", "While closed"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await.len(), 2);
    assert_eq!(fixture.queued_notifications().await, 0);

    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("c", "Fresh"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.queued_notifications().await, 1);
}

#[tokio::test]
async fn a_blocked_senders_mail_goes_to_junk_unannounced() {
    let fixture = fixture(vec![recent("a", "Backlog")]).await;
    fixture.sync().await.unwrap();
    fixture
        .ctx
        .db
        .write(|conn| repo::blocked::block(conn, "alice@example.com", 0))
        .await
        .unwrap();
    let junk = || async {
        fixture
            .ctx
            .db
            .read(|conn| {
                let mut statement = conn.prepare(
                    "SELECT m.subject FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE f.role = 'spam' ORDER BY m.id",
                )?;
                Ok(statement
                    .query_map([], |row| row.get(0))?
                    .collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .unwrap()
    };

    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("b", "Fresh"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Backlog"]);
    assert_eq!(junk().await, ["Fresh"]);
    assert_eq!(fixture.queued_notifications().await, 0);

    // Also what came while the app was closed, which arrives silently.
    fixture.restart();
    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("c", "While closed"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Backlog"]);
    assert_eq!(junk().await, ["Fresh", "While closed"]);
}

#[tokio::test]
async fn rules_sort_mail_after_the_first_download() {
    let fixture = fixture(vec![recent("a", "Report: backlog")]).await;
    fixture.archive_reports().await;
    // The first download is history.
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Report: backlog"]);

    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("b", "Report: fresh"));
    fixture.sync().await.unwrap();
    assert_eq!(fixture.inbox().await, ["Report: backlog"]);
    assert_eq!(fixture.archived().await, ["Report: fresh"]);
    assert_eq!(fixture.queued_notifications().await, 0);

    // Mail that came while the app was closed is new mail too.
    fixture.restart();
    fixture
        .server
        .lock()
        .unwrap()
        .maildrop
        .push(recent("c", "Report: while closed"));
    fixture.sync().await.unwrap();
    assert_eq!(
        fixture.archived().await,
        ["Report: fresh", "Report: while closed"]
    );
}

#[tokio::test]
async fn rules_on_any_header_and_the_body_sort_pop3_mail_at_once() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let fixture = fixture(vec![recent("a", "Backlog")]).await;
    fixture.sync().await.unwrap();
    fixture
        .ctx
        .db
        .write(|conn| {
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: None,
                    name: "Bulk".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![
                        RuleCondition {
                            field: RuleField::Header,
                            header: "X-Mailer".into(),
                            op: RuleOp::Contains,
                            value: "bulk".into(),
                            negate: false,
                        },
                        RuleCondition {
                            field: RuleField::Body,
                            header: String::new(),
                            op: RuleOp::Contains,
                            value: "sale".into(),
                            negate: false,
                        },
                    ],
                    actions: vec![RuleAction::Archive],
                    stop: false,
                },
                0,
            )
        })
        .await
        .unwrap();
    let bulk = |id: &str, mailer: &str| Stored {
        uidl: format!("uidl-{id}"),
        raw: format!(
            "Message-ID: <{id}@example.com>\r\nFrom: Shop <shop@example.com>\r\n\
             To: Me <me@example.com>\r\nSubject: Offers\r\nDate: {}\r\n\
             X-Mailer: {mailer}\r\nContent-Type: text/plain\r\n\r\nA sale today.\r\n",
            chrono::Utc::now().to_rfc2822()
        )
        .into_bytes(),
    };
    {
        let mut server = fixture.server.lock().unwrap();
        server.maildrop.push(bulk("b", "BulkMailer 2"));
        server.maildrop.push(bulk("c", "Desk"));
    }
    fixture.sync().await.unwrap();
    let archived = fixture
        .ctx
        .db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT m.message_id FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE f.role = 'archive'",
            )?;
            Ok(statement
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(archived, ["b@example.com"]);
    // Nothing waits: the whole message came.
    assert_eq!(fixture.queued_notifications().await, 1);
}

#[tokio::test]
async fn deleting_mail_here_completes_at_once_and_never_downloads_it_again() {
    let fixture = fixture(vec![recent("a", "Gone")]).await;
    fixture.sync().await.unwrap();
    let account_id = fixture.config.id;
    let message_id = fixture
        .ctx
        .db
        .write(move |conn| {
            let id: i64 = conn.query_row(
                "SELECT id FROM messages WHERE account_id = ?1",
                [account_id],
                |row| row.get(0),
            )?;
            repo::actions::enqueue(
                conn,
                account_id,
                "delete_permanently",
                Some(id),
                None,
                &serde_json::json!({}),
                None,
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    super::super::complete_device_actions(&fixture.ctx, fixture.config.id)
        .await
        .unwrap();
    assert!(fixture.inbox().await.is_empty());
    assert!(fixture.originals().await.is_empty());
    let state: String = fixture
        .ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT state FROM pending_actions WHERE message_id IS NULL OR message_id = ?1",
                [message_id],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(state, "done");

    fixture.sync().await.unwrap();
    assert!(fixture.retrieved().is_empty());
    assert!(fixture.inbox().await.is_empty());
}

#[tokio::test]
async fn a_missing_original_is_downloaded_again_while_the_server_has_it() {
    let fixture = fixture(vec![recent("a", "Keep")]).await;
    fixture.sync().await.unwrap();
    let account_id = fixture.config.id;
    let (message_id, path): (i64, String) = fixture
        .ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT id, raw_path FROM messages WHERE account_id = ?1",
                [account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    tokio::fs::remove_file(&path).await.unwrap();
    let restored = restore(&fixture.ctx, &fixture.config, message_id)
        .await
        .unwrap();
    assert_ne!(restored, path);
    let raw = tokio::fs::read(&restored).await.unwrap();
    assert!(String::from_utf8(raw).unwrap().contains("Subject: Keep"));

    tokio::fs::remove_file(&restored).await.unwrap();
    fixture.server.lock().unwrap().maildrop.clear();
    let error = restore(&fixture.ctx, &fixture.config, message_id)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer has it"), "{error}");
}

/// A message stored without its body is read from its original when the
/// reader opens it, and the original is downloaded again when it is gone. To
/// the account it stays the message it was (#1181).
#[tokio::test]
async fn an_opened_message_without_a_body_gets_it() {
    let fixture = fixture(vec![recent("a", "Keep")]).await;
    fixture.sync().await.unwrap();
    let mut events = fixture.ctx.bus.subscribe();
    let (_commands, commands) = mpsc::channel(4);
    let (reads_tx, reads) = mpsc::channel(4);
    let (_restores, restores) = mpsc::channel(4);
    let (_settings, settings) = watch::channel(fixture.config.settings.clone());
    let worker = tokio::spawn(run(
        fixture.ctx.clone(),
        fixture.config.clone(),
        Inputs {
            commands,
            reads,
            restores,
            settings,
        },
    ));
    let account_id = fixture.config.id;
    // Everything the account keeps about the message but where its original is.
    let kept = async || {
        let kept = fixture.ctx.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT m.id, m.raw_path, m.body_state, json_array(m.is_read, m.is_starred,
                        m.folder_id, m.date, t.unread_count, p.uidl, p.state, p.size, p.sent_at,
                        p.stored_at, p.missing_since, p.attempts, p.retry_at,
                        (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM pop3_uidls),
                        (SELECT COUNT(*) FROM notification_outbox))
                 FROM messages m JOIN threads t ON t.id = m.thread_id
                 JOIN pop3_uidls p ON p.message_id = m.id WHERE m.account_id = ?1",
                [account_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )?)
        });
        kept.await.unwrap()
    };
    let (message_id, path, _, before) = kept().await;
    // Opens the message, which has no body, and says how that ended.
    let open = async || {
        let failures = fixture.ctx.body_failures.clone();
        let asked = fixture.ctx.db.write(move |conn| {
            conn.execute("DELETE FROM message_bodies", [])?;
            repo::messages::set_body_state(conn, message_id, "none")?;
            failures.asked(conn, account_id, message_id)?;
            repo::messages::begin_body_fetch(conn, message_id)
        });
        assert!(asked.await.unwrap());
        reads_tx
            .send(PriorityFetchCmd::Body(message_id))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let (_, _, state, _) = kept().await;
                if state != "fetching" {
                    return state;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the reader keeps loading")
    };

    assert_eq!(open().await, "cached");
    let (_, same_path, _, after) = kept().await;
    assert_eq!((same_path, &after), (path.clone(), &before));

    tokio::fs::remove_file(&path).await.unwrap();
    assert_eq!(open().await, "cached");
    let (_, new_path, _, after) = kept().await;
    assert_ne!(new_path, path);
    assert_eq!(after, before);
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, CoreEvent::MailNew { .. }), "{event:?}");
        told |= matches!(event, CoreEvent::MailUpdated { .. });
    }
    assert!(told);

    // The server doesn't have it any more either: the reader says so.
    tokio::fs::remove_file(&new_path).await.unwrap();
    fixture.server.lock().unwrap().maildrop.clear();
    assert_eq!(open().await, "none");
    assert_eq!(
        fixture.ctx.body_failures.recorded(message_id),
        Some(BodyFailure::Failed)
    );
    worker.abort();
}

#[test]
fn plans_list_the_newest_first_and_skip_what_is_settled() {
    let listed = |number: u32, uidl: &str| Listed {
        number,
        uidl: uidl.into(),
        size: 10,
    };
    let entry = |state, sent_at, retry_at| KnownUidl {
        state,
        sent_at,
        missing_since: None,
        attempts: 1,
        retry_at,
        retrieved_in: None,
    };
    let known = HashMap::from([
        ("stored".to_owned(), entry(UidlState::Stored, None, None)),
        ("matched".to_owned(), entry(UidlState::Matched, None, None)),
        ("old".to_owned(), entry(UidlState::Skipped, Some(5), None)),
        (
            "recent".to_owned(),
            entry(UidlState::Skipped, Some(50), None),
        ),
        ("due".to_owned(), entry(UidlState::Failed, None, Some(90))),
        (
            "later".to_owned(),
            entry(UidlState::Failed, None, Some(200)),
        ),
        ("never".to_owned(), entry(UidlState::Failed, None, None)),
        // Retrieved in a session that ended without QUIT.
        (
            "unsettled".to_owned(),
            KnownUidl {
                retrieved_in: Some(60),
                ..entry(UidlState::Stored, None, None)
            },
        ),
    ]);
    let listing = [
        listed(1, "stored"),
        listed(2, "old"),
        listed(3, "recent"),
        listed(4, "due"),
        listed(5, "later"),
        listed(6, "never"),
        listed(7, "new"),
        listed(8, "matched"),
        listed(9, "unsettled"),
    ];
    let planned: Vec<_> = plan(&listing, &known, Some(10), false, 100)
        .into_iter()
        .map(|candidate| candidate.uidl)
        .collect();
    assert_eq!(planned, ["new", "due", "recent"]);
    let planned: Vec<_> = plan(&listing, &known, None, false, 100)
        .into_iter()
        .map(|candidate| candidate.uidl)
        .collect();
    assert_eq!(planned, ["new", "due", "recent", "old"]);
    // A server that keeps no mail gets what a session left there again.
    let planned: Vec<_> = plan(&listing, &known, None, true, 100)
        .into_iter()
        .map(|candidate| (candidate.uidl, candidate.release))
        .collect();
    assert_eq!(
        planned,
        [
            ("unsettled".to_owned(), true),
            ("new".to_owned(), false),
            ("due".to_owned(), false),
            ("recent".to_owned(), false),
            ("old".to_owned(), false),
        ]
    );
}

#[tokio::test]
async fn mail_stays_on_the_server_unless_the_setting_removes_it() {
    let fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    fixture.sync().await.unwrap();
    fixture.delete_here("First").await;
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert!(fixture.removed().is_empty());
    assert_eq!(fixture.maildrop(), ["uidl-a", "uidl-b"]);
}

#[tokio::test]
async fn until_downloaded_removes_mail_in_the_session_that_stored_it() {
    let mut fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDownloaded;
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.inbox().await, ["Second", "First"]);
    let session = fixture.last_session();
    let retrieved = session
        .iter()
        .rposition(|command| command.starts_with("RETR"));
    let first_removal = session
        .iter()
        .position(|command| command.starts_with("DELE"));
    assert!(retrieved < first_removal);
    let mut removed = fixture.removed();
    removed.sort();
    assert_eq!(removed, ["DELE 1", "DELE 2"]);
    assert_eq!(session.last().unwrap(), "QUIT");
    assert!(fixture.maildrop().is_empty());

    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert!(fixture.retrieved().is_empty() && fixture.removed().is_empty());
    assert_eq!(fixture.inbox().await.len(), 2);
}

#[tokio::test]
async fn mail_deleted_here_is_removed_from_the_server() {
    let mut fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDeleted;
    fixture.sync().await.unwrap();
    assert!(fixture.removed().is_empty());

    fixture.delete_here("First").await;
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.removed(), ["DELE 1"]);
    assert_eq!(fixture.maildrop(), ["uidl-b"]);
    assert_eq!(fixture.inbox().await, ["Second"]);
}

#[tokio::test]
async fn mail_leaves_the_server_once_it_is_older_than_the_setting_keeps_it() {
    let mut fixture = fixture(vec![recent("a", "Older"), recent("b", "Newer")]).await;
    fixture.config.settings.keep_on_server = KeepOnServer::SevenDays;
    fixture.sync().await.unwrap();
    assert!(fixture.removed().is_empty());

    let account_id = fixture.config.id;
    fixture
        .ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE pop3_uidls SET stored_at = stored_at - 8 * 86400000
                 WHERE account_id = ?1 AND uidl = 'uidl-a'",
                [account_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    fixture.sync().await.unwrap();
    assert_eq!(fixture.removed(), ["DELE 1"]);
    assert_eq!(fixture.maildrop(), ["uidl-b"]);
    // Mail the setting keeps a while longer still goes once deleted here.
    fixture.delete_here("Newer").await;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.removed(), ["DELE 1"]);
    assert!(fixture.maildrop().is_empty());
    assert_eq!(fixture.inbox().await, ["Older"]);
}

#[tokio::test]
async fn a_message_whose_original_is_missing_stays_on_the_server() {
    let mut fixture = fixture(vec![recent("a", "Lost file"), recent("b", "Kept file")]).await;
    fixture.sync().await.unwrap();
    tokio::fs::remove_file(fixture.original("Lost file").await)
        .await
        .unwrap();
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDownloaded;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.removed(), ["DELE 2"]);
    assert_eq!(fixture.maildrop(), ["uidl-a"]);
}

#[tokio::test]
async fn mail_the_account_already_had_stays_on_the_server() {
    let mut fixture = fixture(vec![recent("self", "Note to self")]).await;
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDownloaded;
    fixture.sent_to_self().await;
    fixture.sync().await.unwrap();
    assert_eq!(fixture.known().await["uidl-self"].state, UidlState::Matched);
    assert!(fixture.removed().is_empty());
    assert_eq!(fixture.maildrop(), ["uidl-self"]);
}

#[tokio::test]
async fn a_reused_or_repeated_uidl_keeps_its_messages_on_the_server() {
    let mut fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    fixture.sync().await.unwrap();
    {
        let mut server = fixture.server.lock().unwrap();
        // Another message under a UIDL that was downloaded before, and a
        // second message under the other one.
        let mut reused = recent("other", "Another message entirely");
        reused.uidl = "uidl-a".into();
        server.maildrop[0] = reused;
        let mut repeated = recent("c", "Third");
        repeated.uidl = "uidl-b".into();
        server.maildrop.push(repeated);
    }
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDownloaded;
    fixture.sync().await.unwrap();
    assert!(fixture.removed().is_empty());
    assert_eq!(fixture.maildrop(), ["uidl-a", "uidl-b", "uidl-b"]);
}

#[tokio::test]
async fn a_removal_the_server_refuses_is_tried_again_later() {
    let mut fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDownloaded;
    fixture.server.lock().unwrap().kept.insert("uidl-a".into());
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert_eq!(fixture.maildrop(), ["uidl-a"]);

    fixture.server.lock().unwrap().kept.clear();
    fixture.sync().await.unwrap();
    assert_eq!(fixture.removed(), ["DELE 1"]);
    assert!(fixture.maildrop().is_empty());
}

#[tokio::test]
async fn removals_take_effect_only_when_the_session_ends_with_quit() {
    let mut fixture = fixture(vec![recent("a", "First"), recent("b", "Second")]).await;
    fixture.config.settings.keep_on_server = KeepOnServer::UntilDownloaded;
    fixture.server.lock().unwrap().drop_at_delete = Some(2);
    assert!(matches!(fixture.sync().await, Err(Failure::Other(_))));
    // The downloads were kept, and the server kept everything.
    assert_eq!(fixture.inbox().await, ["Second", "First"]);
    assert_eq!(fixture.maildrop(), ["uidl-a", "uidl-b"]);

    fixture.server.lock().unwrap().drop_at_delete = None;
    assert!(matches!(fixture.sync().await, Ok(Synced::Complete)));
    assert!(fixture.retrieved().is_empty());
    assert!(fixture.maildrop().is_empty());
}

#[tokio::test]
async fn a_pop3_account_is_back_soon_after_its_server() {
    let server = crate::sync::outage::Outage::start().await;
    let fixture = fixture(Vec::new()).await;
    let config = AccountConfig {
        incoming_port: server.port,
        ..fixture.config.clone()
    };
    let (commands, commands_rx) = mpsc::channel(8);
    let (_reads, reads) = mpsc::channel(1);
    let (_restores, restores) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(config.settings.clone());
    let inputs = Inputs {
        commands: commands_rx,
        reads,
        restores,
        settings,
    };
    let worker = tokio::spawn(run(fixture.ctx.clone(), config, inputs));
    server
        .passes(&fixture.ctx, fixture.config.id, || {
            commands
                .try_send(SyncCmd::SyncNow { complete: None })
                .unwrap()
        })
        .await;
    worker.abort();
}

#[tokio::test]
async fn a_pop3_account_tries_once_the_network_is_back() {
    let server = crate::sync::outage::Outage::start().await;
    let fixture = fixture(Vec::new()).await;
    let config = AccountConfig {
        incoming_port: server.port,
        ..fixture.config.clone()
    };
    let (commands, commands_rx) = mpsc::channel(8);
    let (_reads, reads) = mpsc::channel(1);
    let (_restores, restores) = mpsc::channel(1);
    let (_settings, settings) = watch::channel(config.settings.clone());
    let inputs = Inputs {
        commands: commands_rx,
        reads,
        restores,
        settings,
    };
    let worker = tokio::spawn(run(fixture.ctx.clone(), config, inputs));
    server
        .is_tried_once_the_network_is_back(&fixture.ctx.db, || {
            commands.try_send(SyncCmd::NetworkBack).unwrap()
        })
        .await;
    worker.abort();
}
