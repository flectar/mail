//! Where a connection asks for the Session.

use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::db::Db;
use std::sync::Arc;
use std::sync::atomic::AtomicU16;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A server with its Session at `/jmap/session`, or where a test puts it. The
/// well-known address redirects there, as those of Stalwart and Cyrus do.
struct Server {
    origin: String,
    session_at: Mutex<&'static str>,
    /// The sign-in it takes.
    takes: Mutex<&'static str>,
    /// What it answers instead of its Session, when not 200.
    status: AtomicU16,
    /// The path and the sign-in of each request.
    asked: Mutex<Vec<(String, String)>>,
    connections: AtomicU16,
}

const PASSWORD: &str = "example-password";
const BASIC: &str = "Basic bWVAdGVzdC5kZXY6ZXhhbXBsZS1wYXNzd29yZA==";
const BEARER: &str = "Bearer example-password";
const WELL_KNOWN: &str = "/.well-known/jmap";

impl Server {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(Self {
            origin: format!("http://{}", listener.local_addr().unwrap()),
            session_at: Mutex::new("/jmap/session"),
            takes: Mutex::new(BASIC),
            status: AtomicU16::new(200),
            asked: Mutex::default(),
            connections: AtomicU16::new(0),
        });
        let serving = server.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                serving.connections.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(serving.clone().serve(stream));
            }
        });
        server
    }

    async fn serve(self: Arc<Self>, stream: tokio::net::TcpStream) {
        let mut stream = BufReader::new(stream);
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
            let mut sign_in = String::new();
            loop {
                line.clear();
                if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("authorization")
                {
                    sign_in = value.trim().to_owned();
                }
            }
            let (status, location, body) = self.answer(&path, &sign_in);
            self.asked.lock().unwrap().push((path, sign_in));
            let answer = format!(
                "HTTP/1.1 {status} Answer\r\n{location}Content-Type: application/json\r\n\
                 Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            if stream.get_mut().write_all(answer.as_bytes()).await.is_err() {
                return;
            }
        }
    }

    fn answer(&self, path: &str, sign_in: &str) -> (u16, String, String) {
        let session_at = *self.session_at.lock().unwrap();
        if path == WELL_KNOWN {
            return (307, format!("Location: {session_at}\r\n"), String::new());
        }
        if path != session_at {
            return (404, String::new(), String::new());
        }
        if sign_in != *self.takes.lock().unwrap() {
            return (401, String::new(), String::new());
        }
        match self.status.load(Ordering::SeqCst) {
            200 => (200, String::new(), tests::session_body(&self.origin, true)),
            status => (status, String::new(), String::new()),
        }
    }

    /// The paths asked for since the last call, with the first word of the
    /// sign-in.
    fn asked(&self) -> Vec<(String, String)> {
        let asked = std::mem::take(&mut *self.asked.lock().unwrap());
        let scheme = |sign_in: String| sign_in.split(' ').next().unwrap_or_default().to_owned();
        asked
            .into_iter()
            .map(|(path, sign_in)| (path, scheme(sign_in)))
            .collect()
    }
}

struct Account {
    _dir: tempfile::TempDir,
    db: Db,
    credentials: CredentialStoreHandle,
    config: AccountConfig,
}

impl Account {
    async fn on(server: &Server) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("mail.db")).unwrap();
        let credentials: CredentialStoreHandle = Arc::new(DevelopmentFileCredentialStore::new(
            dir.path().join("credentials.json"),
        ));
        credentials::store_async(credentials.clone(), 1, Slot::Password, PASSWORD.into())
            .await
            .unwrap();
        let origin = server.origin.clone();
        let config = db
            .write(move |conn| {
                crate::db::testutil::seed_account(conn);
                conn.execute(
                    "UPDATE accounts SET mail_protocol = 'jmap', jmap_url = ?1,
                                         email = 'me@test.dev', username = 'me@test.dev'
                     WHERE id = 1",
                    [origin],
                )?;
                Ok(crate::db::repo::accounts::get_config(conn, 1)?.unwrap())
            })
            .await
            .unwrap();
        Self {
            _dir: dir,
            db,
            credentials,
            config,
        }
    }

    async fn connect(&self) -> Result<ConnectedClient> {
        connect_signed_in(&self.db, &self.credentials, &self.config).await
    }

    /// Whether the store knows where the Session is.
    async fn knows(&self) -> bool {
        self.db
            .read(|conn| {
                Ok(conn
                    .query_row("SELECT session_url FROM jmap_sync_state", [], |row| {
                        row.get::<_, Option<String>>(0)
                    })
                    .optional()?
                    .flatten()
                    .is_some())
            })
            .await
            .unwrap()
    }
}

fn paths(asked: &[(String, String)]) -> Vec<&str> {
    asked.iter().map(|(path, _)| path.as_str()).collect()
}

/// The first connection looks for the Session. The next one asks for it where
/// it was, with the sign-in that worked, and goes on over that connection.
#[tokio::test]
async fn a_start_asks_for_the_session_once() {
    let server = Server::start().await;
    let account = Account::on(&server).await;
    account.connect().await.unwrap();
    assert!(server.asked().len() > 1);

    // Another run of the app remembers nothing else.
    {
        let mut schemes = authentication_schemes().lock().unwrap();
        schemes.retain(|of, _| !of.starts_with(&server.origin));
    }
    let before = server.connections.load(Ordering::SeqCst);
    let connected = account.connect().await.unwrap();
    let once = [("/jmap/session".to_owned(), "Basic".to_owned())];
    assert_eq!(server.asked(), once);
    assert_eq!(connected.account_id, "mail-account");
    assert_eq!(connected.client.headers()["authorization"], BASIC);

    // The Session told how long the server holds mail, and is where it is
    // read again.
    assert_eq!(connected.max_delayed_send().await, 0);
    assert_eq!(server.asked(), []);
    assert!(!connected.session_moved().await.unwrap());
    assert_eq!(server.asked(), once);
    let after = server.connections.load(Ordering::SeqCst);
    assert_eq!(after, before + 1);
}

/// A Session that went elsewhere, or that takes another sign-in now, is looked
/// for in the same connection, and found at once by the next.
#[tokio::test]
async fn a_session_that_moved_is_looked_for() {
    let server = Server::start().await;
    let account = Account::on(&server).await;
    account.connect().await.unwrap();
    *server.session_at.lock().unwrap() = "/new/session";
    server.asked();
    account.connect().await.unwrap();
    let asked = server.asked();
    assert_eq!(paths(&asked)[..2], ["/jmap/session", WELL_KNOWN]);
    account.connect().await.unwrap();
    assert_eq!(paths(&server.asked()), ["/new/session"]);

    *server.takes.lock().unwrap() = BEARER;
    account.connect().await.unwrap();
    server.asked();
    account.connect().await.unwrap();
    let once = [("/new/session".to_owned(), "Bearer".to_owned())];
    assert_eq!(server.asked(), once);
}

/// What was found is for one server and one login, and not for ever.
#[tokio::test]
async fn what_is_known_is_for_this_server_and_login() {
    let server = Server::start().await;
    let mut account = Account::on(&server).await;
    account.connect().await.unwrap();
    account.config.username = "me".into();
    server.asked();
    // The server knows no such login.
    account.connect().await.err().unwrap();
    assert_eq!(paths(&server.asked())[0], WELL_KNOWN);

    account.config.username = "me@test.dev".into();
    let long_ago = now_ms() - SESSION_KNOWN_FOR.as_millis() as i64 - 1;
    account
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE jmap_sync_state SET session_found_at = ?1",
                [long_ago],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    account.connect().await.unwrap();
    assert_eq!(paths(&server.asked())[0], WELL_KNOWN);
    account.connect().await.unwrap();
    assert_eq!(paths(&server.asked()), ["/jmap/session"]);
}

/// A server that asks to wait isn't asked elsewhere, and keeps its place. One
/// with another trouble is looked for, which says what is wrong as before.
#[tokio::test]
async fn a_limit_ends_the_search() {
    let server = Server::start().await;
    let account = Account::on(&server).await;
    account.connect().await.unwrap();
    server.asked();
    server.status.store(429, Ordering::SeqCst);
    let error = account.connect().await.err().unwrap();
    assert!(matches!(error, CoreError::RateLimited { .. }), "{error}");
    assert_eq!(paths(&server.asked()), ["/jmap/session"]);

    server.status.store(500, Ordering::SeqCst);
    account.connect().await.err().unwrap();
    assert!(paths(&server.asked()).contains(&WELL_KNOWN));
    assert!(account.knows().await);
    server.status.store(200, Ordering::SeqCst);
    account.connect().await.unwrap();
    assert_eq!(paths(&server.asked()), ["/jmap/session"]);
}
