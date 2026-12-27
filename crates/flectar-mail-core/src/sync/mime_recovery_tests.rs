//! Local TLS transcripts exercise the real async-imap decoder and sync paths.
use super::*;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const CERT: &str = include_str!("../../tests/fixtures/tls/server.pem");
const KEY: &str = include_str!("../../tests/fixtures/tls/server-key.pem");
const TEXT_PLAN: &str = "(\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" 6 1)";

#[derive(Clone, Copy)]
enum Behavior {
    /// Every message has a text it sends.
    Plain,
    /// As `Plain`, but after the fixture's connection a request for message 2
    /// is refused until its folder is opened once more.
    Left,
    Broken,
    Denied,
    Reauth,
    Reset,
    GlobalLegacy,
    GlobalExtended,
    /// UID 2 is a small read receipt, UID 3 a large one that returns the
    /// original with its files.
    Receipt,
    /// Like a server that answers BODY[1.MIME] of a message that is one part
    /// with the part's content rather than the message's header. UIDs 1 and
    /// 2 are quoted-printable HTML, and UID 3 is a file alone.
    WholeBodyMimeIsText,
    /// The server turns down every FETCH of a body or BODYSTRUCTURE that
    /// asks for UID 2 with a NO, after sending the other messages, as
    /// Dovecot can for one it can't read. Its header comes.
    Refused,
    /// Like Outlook, the server answers NIL for the plain part of each
    /// message. That part is empty, except in UID 3. The HTML part comes.
    NilPlainPart,
    /// The server answers NIL for every part. UID 1 is an empty text, and
    /// the others an empty text beside an empty HTML.
    NilParts,
    /// Every message shows four pictures. The first is answered at once, and
    /// the others once all three were asked for. With `lost`, the first
    /// connection after the fixture's closes after the second.
    Pictures {
        lost: bool,
    },
}

/// The BODYSTRUCTURE of a message for [`Behavior::Pictures`].
fn pictures_plan() -> String {
    let pictures: String = (0..4)
        .map(|n| {
            format!(
                "(\"IMAGE\" \"PNG\" (\"NAME\" \"{n}.png\") \"<p{n}@test.dev>\" NIL \"BASE64\" 8)"
            )
        })
        .collect();
    format!(
        "((\"TEXT\" \"HTML\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" 6 1){pictures} \"RELATED\" (\"BOUNDARY\" \"b\") NIL NIL)"
    )
}

/// The quoted-printable HTML a message of one part is. A header read from
/// it would end at its empty line.
const QP_HTML: &str = "<html><body>\r\n\r\n<p class=3D\"note\">Caf=C3=A9 =E2=80=94 the=\r\n plan</p>\r\n<img src=3D\"https://cdn.example.test/logo.png\" alt=3D\"logo\">\r\n</body></html>\r\n";
/// A file sent alone, the bytes 0, 1, 2 and 255.
const LONE_FILE: &str = "AAEC/w==\r\n";

/// The BODYSTRUCTURE of UID `uid` for [`Behavior::WholeBodyMimeIsText`].
fn whole_body_plan(uid: u32) -> String {
    if uid == 3 {
        format!(
            "(\"APPLICATION\" \"OCTET-STREAM\" (\"NAME\" \"data.bin\") NIL NIL \"BASE64\" {})",
            LONE_FILE.len()
        )
    } else {
        format!(
            "(\"TEXT\" \"HTML\" (\"CHARSET\" \"UTF-8\") NIL NIL \"QUOTED-PRINTABLE\" {} 6)",
            QP_HTML.len()
        )
    }
}

/// The BODYSTRUCTURE of UID `uid` for [`Behavior::NilPlainPart`].
fn nil_plain_part_plan(uid: u32) -> String {
    let plain_size = if uid == 3 { 12 } else { 0 };
    format!(
        "((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"US-ASCII\") NIL NIL \"QUOTED-PRINTABLE\" {plain_size} 0)(\"TEXT\" \"HTML\" (\"CHARSET\" \"UTF-8\") NIL NIL \"QUOTED-PRINTABLE\" {} 6) \"ALTERNATIVE\" (\"BOUNDARY\" \"b\") NIL NIL)",
        QP_HTML.len()
    )
}

/// The BODYSTRUCTURE of UID `uid` for [`Behavior::NilParts`].
fn nil_parts_plan(uid: u32) -> String {
    let part = |kind: &str| {
        format!("(\"TEXT\" \"{kind}\" (\"CHARSET\" \"US-ASCII\") NIL NIL \"7BIT\" 0 0)")
    };
    if uid == 1 {
        return part("PLAIN");
    }
    format!(
        "({}{} \"ALTERNATIVE\" (\"BOUNDARY\" \"b\") NIL NIL)",
        part("PLAIN"),
        part("HTML")
    )
}

/// The Content-Type and Content-Transfer-Encoding fields of UID `uid`'s
/// header, and its text.
fn whole_body(behavior: Behavior, uid: u32) -> (String, String) {
    match behavior {
        Behavior::WholeBodyMimeIsText if uid == 3 => (
            "Content-Type: application/octet-stream; name=\"data.bin\"\r\nContent-Transfer-Encoding: base64\r\n\r\n".into(),
            LONE_FILE.into(),
        ),
        Behavior::WholeBodyMimeIsText => (
            "Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n".into(),
            QP_HTML.into(),
        ),
        _ => (
            "Content-Type: text/plain; charset=utf-8\r\n\r\n".into(),
            format!("Body {uid}"),
        ),
    }
}

const RECEIPT_PLAN: &str = "((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"US-ASCII\") NIL NIL \"7BIT\" 29 1)(\"MESSAGE\" \"DISPOSITION-NOTIFICATION\" NIL NIL NIL \"7BIT\" 140) \"REPORT\" (\"REPORT-TYPE\" \"disposition-notification\" \"BOUNDARY\" \"b\") NIL NIL)";
const LARGE_RECEIPT_PLAN: &str = "((\"TEXT\" \"PLAIN\" (\"CHARSET\" \"US-ASCII\") NIL NIL \"7BIT\" 29 1)(\"MESSAGE\" \"DISPOSITION-NOTIFICATION\" NIL NIL NIL \"7BIT\" 140)(\"APPLICATION\" \"PDF\" (\"NAME\" \"plan.pdf\") NIL NIL \"BASE64\" 400000) \"REPORT\" (\"REPORT-TYPE\" \"disposition-notification\" \"BOUNDARY\" \"b\") NIL NIL)";

fn receipt_raw() -> String {
    "Message-ID: <receipt-2@example.test>\r\nFrom: Ana <ana@example.test>\r\nTo: reader@example.test\r\nSubject: Read: Plan\r\nDate: Tue, 01 Sep 2026 12:30:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: multipart/report; report-type=disposition-notification; boundary=\"b\"\r\n\r\n--b\r\nContent-Type: text/plain; charset=us-ascii\r\n\r\nYour message was displayed.\r\n--b\r\nContent-Type: message/disposition-notification\r\n\r\nFinal-Recipient: rfc822; ana@example.test\r\nOriginal-Message-ID: <plan@example.test>\r\nDisposition: manual-action/MDN-sent-manually; displayed\r\n\r\n--b--\r\n".into()
}

/// What the server does with each command before it answers.
type Meanwhile = Arc<Mutex<Option<Box<dyn Fn(&str) + Send>>>>;

struct Fixture {
    ctx: SyncCtx,
    config: AccountConfig,
    folder: Folder,
    ids: Vec<i64>,
    commands: Arc<Mutex<Vec<(usize, String)>>>,
    meanwhile: Meanwhile,
    server: tokio::task::JoinHandle<()>,
    _dir: Option<tempfile::TempDir>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}
fn raw(uid: u32) -> String {
    format!(
        "Message-ID: <fixture-{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: reader@example.test\r\nSubject: Message {uid}\r\nDate: Tue, 01 Sep 2026 12:00:00 +0000\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nBody {uid}"
    )
}
fn uids(set: &str) -> Vec<u32> {
    set.split(',')
        .flat_map(|part| {
            let mut ends = part.split(':').map(|n| n.parse::<u32>().unwrap());
            let first = ends.next().unwrap();
            first..=ends.next().unwrap_or(first)
        })
        .collect()
}
async fn fixture(behavior: Behavior) -> (Fixture, Option<Session>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Arc::new(Paths::for_tests(dir.path()));
    let db = Db::open(&dir.path().join("mail.db")).unwrap();
    let calendar_db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
    let credentials: CredentialStoreHandle = Arc::new(
        credentials::DevelopmentFileCredentialStore::new(dir.path().join("credentials.json")),
    );
    let ctx = SyncCtx::for_tests(db, calendar_db, paths, credentials);
    let (mut fixture, session) = fixture_in(ctx, behavior).await;
    fixture._dir = Some(dir);
    (fixture, session)
}
async fn fixture_in(ctx: SyncCtx, behavior: Behavior) -> (Fixture, Option<Session>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_slice(CERT.as_bytes()).unwrap()],
        PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap(),
    )
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
    let commands = Arc::new(Mutex::new(Vec::new()));
    let log = commands.clone();
    let meanwhile = Meanwhile::default();
    let before_answer = meanwhile.clone();
    let server = tokio::spawn(async move {
        for connection in 0.. {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(acceptor.accept(tcp).await.unwrap());
            stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
            let mut held = Vec::new();
            let mut ends = Vec::new();
            let mut pictures = 0;
            let mut opened = 0;
            loop {
                let mut line = String::new();
                if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                log.lock().unwrap().push((connection, line.clone()));
                if let Some(meanwhile) = &*before_answer.lock().unwrap() {
                    meanwhile(&line);
                }
                let parts: Vec<_> = line.split_whitespace().collect();
                let tag = parts[0];
                let mut response = String::new();
                let mut refused = false;
                match parts[1] {
                    "LOGIN" if connection > 0 && matches!(behavior, Behavior::Reauth) => {
                        stream
                            .write_all(
                                format!("{tag} NO [AUTHENTICATIONFAILED] denied\r\n").as_bytes(),
                            )
                            .await
                            .unwrap();
                        continue;
                    }
                    "LOGIN" => {}
                    "CAPABILITY" => {
                        response.push_str("* CAPABILITY IMAP4rev1\r\n");
                    }
                    "SELECT" => {
                        opened += 1;
                        let validity = if connection > 0 && matches!(behavior, Behavior::Reset) {
                            8
                        } else {
                            7
                        };
                        response =
                            format!("* 3 EXISTS\r\n* OK [UIDVALIDITY {validity}] namespace\r\n");
                        if matches!(behavior, Behavior::Plain | Behavior::Left) {
                            response.push_str("* OK [UIDNEXT 4] next\r\n");
                        }
                    }
                    "UID" => {
                        assert_eq!(parts[2], "FETCH");
                        let requested = uids(parts[3]);
                        if matches!(behavior, Behavior::Left)
                            && connection > 0
                            && opened < 2
                            && requested.contains(&2)
                        {
                            stream
                                .write_all(format!("{tag} NO [EXPUNGEISSUED] gone\r\n").as_bytes())
                                .await
                                .unwrap();
                            continue;
                        }
                        if line.contains("BODYSTRUCTURE") && matches!(behavior, Behavior::Denied) {
                            stream
                                .write_all(format!("{tag} NO [NOPERM] denied\r\n").as_bytes())
                                .await
                                .unwrap();
                            continue;
                        }
                        let picture = (2..=5u8).find(|n| line.contains(&format!("BODY.PEEK[{n}]")));
                        if let (Behavior::Pictures { lost }, Some(n)) = (behavior, picture) {
                            use base64::Engine;
                            let mime = "Content-Type: image/png\r\nContent-Transfer-Encoding: base64\r\n\r\n";
                            let body = base64::engine::general_purpose::STANDARD.encode([n; 3000]);
                            let uid = requested[0];
                            pictures += 1;
                            held.push(format!("* {uid} FETCH (UID {uid} BODY[{n}.MIME] {{{}}}\r\n{mime} BODY[{n}] {{{}}}\r\n{body})\r\n", mime.len(), body.len()));
                            ends.push(format!("{tag} OK complete\r\n"));
                            if connection > 1 || pictures == 1 || held.len() == 3 {
                                let closes = lost && connection == 1 && pictures > 1;
                                if closes {
                                    held.truncate(1);
                                    ends.truncate(1);
                                }
                                // Like Dovecot, which completes what it's asked
                                // in one packet after all of its content.
                                for answer in held.drain(..).chain(ends.drain(..)) {
                                    stream.write_all(answer.as_bytes()).await.unwrap();
                                }
                                if closes {
                                    break;
                                }
                            }
                            continue;
                        }
                        for uid in requested {
                            if uid == 2
                                && matches!(behavior, Behavior::Refused)
                                && !line.contains("INTERNALDATE")
                            {
                                refused = true;
                                continue;
                            }
                            if line.contains("BODYSTRUCTURE") {
                                if uid == 2
                                    && matches!(
                                        behavior,
                                        Behavior::GlobalLegacy | Behavior::GlobalExtended
                                    )
                                {
                                    let plan = if matches!(behavior, Behavior::GlobalLegacy) {
                                        "(\"MESSAGE\" \"GLOBAL\" NIL NIL NIL \"7BIT\" 123)"
                                            .to_owned()
                                    } else {
                                        format!(
                                            "(\"MESSAGE\" \"GLOBAL\" NIL NIL NIL \"7BIT\" 123 (NIL NIL NIL NIL NIL NIL NIL NIL NIL NIL) {TEXT_PLAN} 1)"
                                        )
                                    };
                                    response.push_str(&format!(
                                        "* {uid} FETCH (UID {uid} BODYSTRUCTURE {plan})\r\n"
                                    ));
                                    continue;
                                }
                                if matches!(behavior, Behavior::Receipt) && uid > 1 {
                                    let plan = if uid == 2 {
                                        RECEIPT_PLAN
                                    } else {
                                        LARGE_RECEIPT_PLAN
                                    };
                                    response.push_str(&format!(
                                        "* {uid} FETCH (UID {uid} BODYSTRUCTURE {plan})\r\n"
                                    ));
                                    continue;
                                }
                                if matches!(behavior, Behavior::WholeBodyMimeIsText) {
                                    response.push_str(&format!(
                                        "* {uid} FETCH (UID {uid} BODYSTRUCTURE {})\r\n",
                                        whole_body_plan(uid)
                                    ));
                                    continue;
                                }
                                if matches!(behavior, Behavior::NilPlainPart) {
                                    response.push_str(&format!(
                                        "* {uid} FETCH (UID {uid} BODYSTRUCTURE {})\r\n",
                                        nil_plain_part_plan(uid)
                                    ));
                                    continue;
                                }
                                if matches!(behavior, Behavior::NilParts) {
                                    response.push_str(&format!(
                                        "* {uid} FETCH (UID {uid} BODYSTRUCTURE {})\r\n",
                                        nil_parts_plan(uid)
                                    ));
                                    continue;
                                }
                                if matches!(behavior, Behavior::Pictures { .. }) {
                                    response.push_str(&format!(
                                        "* {uid} FETCH (UID {uid} BODYSTRUCTURE {})\r\n",
                                        pictures_plan()
                                    ));
                                    continue;
                                }
                                if uid == 2 && !matches!(behavior, Behavior::Plain | Behavior::Left)
                                {
                                    response
                                        .push_str("* 2 FETCH (UID 2 BODYSTRUCTURE (BOGUS))\r\n");
                                    break;
                                }
                                response.push_str(&format!(
                                    "* {uid} FETCH (UID {uid} BODYSTRUCTURE {TEXT_PLAN})\r\n"
                                ));
                            } else if matches!(behavior, Behavior::NilParts)
                                && !line.contains("RFC822.SIZE")
                            {
                                let (_, items) = line.trim_end().split_once("(UID ").unwrap();
                                let nothing =
                                    items.replace("BODY.PEEK[", "BODY[").replace(']', "] NIL");
                                response
                                    .push_str(&format!("* {uid} FETCH (UID {uid} {nothing}\r\n"));
                            } else if line.contains("BODY.PEEK[TEXT]") {
                                assert!(
                                    line.contains("BODY.PEEK[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[TEXT]"),
                                    "unexpected fetch: {line}"
                                );
                                let (header, text) = whole_body(behavior, uid);
                                response.push_str(&format!("* {uid} FETCH (UID {uid} BODY[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] {{{}}}\r\n{header} BODY[TEXT] {{{}}}\r\n{text})\r\n", header.len(), text.len()));
                            } else if line.contains("HEADER.FIELDS") {
                                let header = raw(uid);
                                response.push_str(&format!("* {uid} FETCH (UID {uid} FLAGS () BODY[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID CONTENT-TYPE)] {{{}}}\r\n{header})\r\n", header.len()));
                            } else if line.contains("BODY.PEEK[]") {
                                let message = if matches!(behavior, Behavior::Receipt) {
                                    assert_eq!(uid, 2, "only the small receipt comes whole");
                                    receipt_raw()
                                } else {
                                    raw(uid)
                                };
                                response.push_str(&format!(
                                    "* {uid} FETCH (UID {uid} BODY[] {{{}}}\r\n{message})\r\n",
                                    message.len()
                                ));
                            } else if matches!(behavior, Behavior::NilPlainPart) {
                                assert!(line.contains("BODY.PEEK[1.MIME] BODY.PEEK[1] BODY.PEEK[2.MIME] BODY.PEEK[2]"), "unexpected fetch: {line}");
                                let mime = "Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n";
                                response.push_str(&format!("* {uid} FETCH (UID {uid} BODY[1.MIME] NIL BODY[1] NIL BODY[2.MIME] {{{}}}\r\n{mime} BODY[2] {{{}}}\r\n{QP_HTML})\r\n", mime.len(), QP_HTML.len()));
                            } else {
                                assert!(line.contains("BODY.PEEK[1]"), "unexpected fetch: {line}");
                                let (mime, body) = match behavior {
                                    Behavior::WholeBodyMimeIsText => {
                                        let (_, text) = whole_body(behavior, uid);
                                        (text.clone(), text)
                                    }
                                    _ => (
                                        "Content-Type: text/plain; charset=utf-8\r\n\r\n".into(),
                                        format!("Body {uid}"),
                                    ),
                                };
                                response.push_str(&format!("* {uid} FETCH (UID {uid} BODY[1.MIME] {{{}}}\r\n{mime} BODY[1] {{{}}}\r\n{body})\r\n", mime.len(), body.len()));
                            }
                        }
                    }
                    "LOGOUT" => {
                        response.push_str("* BYE closing\r\n");
                    }
                    other => panic!("unexpected command: {other}"),
                }
                if refused {
                    response.push_str(&format!("{tag} NO [SERVERBUG] Internal error occurred\r\n"));
                } else {
                    response.push_str(&format!("{tag} OK complete\r\n"));
                }
                stream.write_all(response.as_bytes()).await.unwrap();
                if parts[1] == "LOGOUT" {
                    break;
                }
            }
        }
    });
    let (mut config, folder) = ctx
        .db
        .write(move |conn| {
            let id = repo::accounts::insert(
                conn,
                &repo::accounts::NewAccount {
                    email: "reader@example.test",
                    display_name: None,
                    avatar_url: None,
                    provider: Provider::Generic,
                    auth_kind: AuthKind::Password,
                    mail_protocol: MailProtocol::Imap,
                    username: "reader@example.test",
                    jmap_url: "",
                    jmap_account_id: None,
                    ews_url: "",
                    incoming_host: "127.0.0.1",
                    incoming_port: port,
                    smtp_host: "127.0.0.1",
                    smtp_port: 465,
                },
                &crate::db::testutil::account_settings(),
            )?;
            let folder_id =
                repo::folders::upsert(conn, id, "INBOX", Some("/"), Some(roles::INBOX))?;
            repo::folders::set_uid_state(conn, folder_id, Some(7), Some(4))?;
            Ok((
                repo::accounts::get_config(conn, id)?.unwrap(),
                repo::folders::get(conn, folder_id)?.unwrap(),
            ))
        })
        .await
        .unwrap();
    config.settings.connection = MailConnectionSettings {
        incoming_security: ConnectionSecurity::Tls,
        smtp_security: ConnectionSecurity::Tls,
        trusted_certificate_pem: CERT.into(),
        proxy: Default::default(),
        incoming_login: Default::default(),
        smtp_login: Default::default(),
        smtp_username: None,
        server_timeout_secs: None,
        oauth_login_email: None,
        certificate_exceptions: Vec::new(),
        dhe_servers: Vec::new(),
    };
    credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        Slot::Password,
        "fixture-secret".into(),
    )
    .await
    .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    select_folder_for_remote_read(&ctx, &mut session, &folder)
        .await
        .unwrap();
    let headers = imap::fetch_headers(&mut session, "1:3").await.unwrap();
    store_headers(&ctx, &config, &folder, headers, None, NewHeaders::Insert)
        .await
        .unwrap();
    let folder_id = folder.id;
    let ids = ctx
        .db
        .read(move |conn| {
            (1..=3)
                .map(|uid| {
                    Ok(repo::messages::by_folder_uid(conn, folder_id, uid)?
                        .unwrap()
                        .id)
                })
                .collect::<Result<Vec<_>>>()
        })
        .await
        .unwrap();
    (
        Fixture {
            ctx,
            config,
            folder,
            ids,
            commands,
            meanwhile,
            server,
            _dir: None,
        },
        Some(session),
    )
}
async fn open_second(f: &Fixture, session: &mut Option<Session>) -> Result<()> {
    let id = f.ids[1];
    f.ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET body_state='fetching' WHERE id=?1",
                [id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        fetch_one_body(&f.ctx, &f.config, session, id),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn headers_survive_parse_failure_and_open_reconnects_without_marking_seen() {
    let (f, mut session) = fixture(Behavior::Broken).await;
    open_second(&f, &mut session).await.unwrap();
    let ids = f.ids.clone();
    f.ctx
        .db
        .read(move |conn| {
            for id in &ids {
                assert!(repo::messages::get_row(conn, *id)?.is_some());
            }
            let row = repo::messages::get_row(conn, ids[1])?.unwrap();
            assert_eq!(row.body_state, "cached");
            assert!(!row.is_read);
            assert!(row.raw_path.is_some());
            Ok(())
        })
        .await
        .unwrap();
    let commands = f.commands.lock().unwrap();
    assert!(
        commands
            .iter()
            .any(|(c, line)| *c == 0 && line.contains("BODYSTRUCTURE"))
    );
    assert!(
        commands
            .iter()
            .any(|(c, line)| *c == 1 && line.contains("SELECT"))
    );
    assert!(
        commands
            .iter()
            .any(|(c, line)| *c == 1 && line.contains("BODY.PEEK[]"))
    );
    assert!(
        !commands
            .iter()
            .any(|(_, line)| line.contains("STORE") || line.contains("LOGOUT"))
    );
}

#[tokio::test]
async fn priority_fetch_bypasses_daily_backoff_and_clears_failures() {
    let (f, mut session) = fixture(Behavior::Broken).await;
    let failures: Vec<_> = f.ids.iter().map(|&id| (id, "decode".into())).collect();
    for _ in 0..21 {
        record_content_failure_details(&f.ctx, failures.clone())
            .await
            .unwrap();
    }
    let ids = f.ids.clone();
    let folder_id = f.folder.id;
    let account_id = f.config.id;
    f.ctx
        .db
        .write(move |conn| {
            assert!(
                repo::messages::missing_bodies_page_since(conn, folder_id, 10, None, None)?
                    .is_empty()
            );
            let failures = repo::sync_failures::due_content(conn, account_id, i64::MAX, 10)?;
            assert_eq!(failures.len(), ids.len());
            for failure in failures {
                assert_eq!(failure.attempts, 21);
                assert_eq!(failure.next_retry_at, Some(failure.updated_at + 86_400_000));
            }
            for id in ids {
                assert!(repo::messages::begin_body_fetch(conn, id)?);
            }
            Ok(())
        })
        .await
        .unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        fetch_bodies_batch(&f.ctx, &f.config, &mut session, &f.ids),
    )
    .await
    .unwrap()
    .unwrap();
    let ids = f.ids.clone();
    f.ctx
        .db
        .read(move |conn| {
            // Both selective content and the full-message compatibility
            // fallback must clear the accumulated retry history on success.
            for id in ids {
                assert_eq!(
                    repo::messages::get_row(conn, id)?.unwrap().body_state,
                    "cached"
                );
                assert_eq!(repo::sync_failures::content_attempts(conn, id)?, 0);
            }
            Ok(())
        })
        .await
        .unwrap();
}

/// A message the server won't send is set aside to wait longer each time,
/// rather than going back first in line, where it stopped every body after
/// it (#968). The connection that met it stops, and the messages beside it
/// come on the next.
#[tokio::test]
async fn background_sets_aside_a_refused_uid_and_caches_both_siblings() {
    let (f, session) = fixture(Behavior::Refused).await;
    drop(session);
    let items = f
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i as i64 + 1))
        .collect();
    let queue = Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from([
        BodyChunk {
            folder_id: f.folder.id,
            folder_name: "INBOX".into(),
            uid_validity: Some(7),
            items,
        },
    ])));
    let persisted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (_settings, rx) = watch::channel(f.config.settings.clone());
    let drain = || {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            body_worker(
                f.ctx.clone(),
                f.config.clone(),
                None,
                Traffic::Bulk,
                queue.clone(),
                persisted.clone(),
                rx.clone(),
            ),
        )
    };
    let first = drain().await.unwrap().map(drop);
    assert!(matches!(first, Err(CoreError::ImapRefused(_))), "{first:?}");
    drain().await.unwrap().unwrap();
    assert_eq!(persisted.load(std::sync::atomic::Ordering::Relaxed), 2);
    assert!(queue.lock().await.is_empty());
    let ids = f.ids.clone();
    let account_id = f.config.id;
    f.ctx
        .db
        .read(move |conn| {
            for i in [0, 2] {
                assert_eq!(
                    repo::messages::get_row(conn, ids[i])?.unwrap().body_state,
                    "cached"
                );
            }
            assert_eq!(
                repo::messages::get_row(conn, ids[1])?.unwrap().body_state,
                "none"
            );
            let failures = repo::sync_failures::due_content(conn, account_id, i64::MAX, 10)?;
            assert_eq!(failures.len(), 1, "{failures:?}");
            assert_eq!(failures[0].message_id, Some(ids[1]));
            assert!(failures[0].last_error.contains("SERVERBUG"), "{failures:?}");
            assert!(failures[0].next_retry_at.is_some_and(|at| at > now_ms()));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn background_isolates_bad_uid_and_caches_both_siblings() {
    let (f, session) = fixture(Behavior::Broken).await;
    drop(session);
    let items = f
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i as i64 + 1))
        .collect();
    let queue = Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from([
        BodyChunk {
            folder_id: f.folder.id,
            folder_name: "INBOX".into(),
            uid_validity: Some(7),
            items,
        },
    ])));
    let persisted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (_settings, rx) = watch::channel(f.config.settings.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        body_worker(
            f.ctx.clone(),
            f.config.clone(),
            None,
            Traffic::Bulk,
            queue,
            persisted.clone(),
            rx,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(persisted.load(std::sync::atomic::Ordering::Relaxed), 2);
    let ids = f.ids.clone();
    f.ctx
        .db
        .read(move |conn| {
            for i in [0, 2] {
                assert_eq!(
                    repo::messages::get_row(conn, ids[i])?.unwrap().body_state,
                    "cached"
                );
            }
            assert_eq!(
                repo::messages::get_row(conn, ids[1])?.unwrap().body_state,
                "none"
            );
            assert!(
                conn.query_row(
                    "SELECT count(*) FROM sync_failures WHERE message_id=?1",
                    [ids[1]],
                    |r| r.get::<_, i64>(0)
                )? > 0
            );
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        !f.commands
            .lock()
            .unwrap()
            .iter()
            .any(|(_, line)| line.contains("BODY.PEEK[]"))
    );
    // A subsequent drain must respect the poison message's deadline without
    // opening another connection or repeating the no-progress failure.
    let command_count = f.commands.lock().unwrap().len();
    let mut config = f.config.clone();
    config.settings.mail_history = MailHistory::All;
    crate::db::testutil::store_settings(&f.ctx.db, &config).await;
    let (_settings, mut rx) = watch::channel(config.settings.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        drain_missing_bodies(&f.ctx, &config, &mut rx),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(f.commands.lock().unwrap().len(), command_count);
}

async fn foreground_busy(ctx: &SyncCtx) -> bool {
    let pace = ctx.pace.clone();
    ctx.db
        .read(move |conn| repo::messages::foreground_busy(conn, &pace))
        .await
        .unwrap()
}

/// Work in the background waits while bodies download ahead, and not for
/// bodies that wait for a download no one makes now.
#[tokio::test]
async fn the_foreground_is_busy_only_while_bodies_download() {
    let (f, session) = fixture(Behavior::Broken).await;
    drop(session);
    let mut settings = f.config.settings.clone();
    settings.mail_history = MailHistory::All;
    let drained = |settings: crate::models::AccountSettings| {
        let f = &f;
        async move {
            let mut config = f.config.clone();
            config.settings = settings.clone();
            crate::db::testutil::store_settings(&f.ctx.db, &config).await;
            let (_settings, mut rx) = watch::channel(settings);
            tokio::time::timeout(
                std::time::Duration::from_secs(20),
                drain_missing_bodies(&f.ctx, &config, &mut rx),
            )
            .await
            .unwrap()
        }
    };
    assert!(!foreground_busy(&f.ctx).await);

    // The download waits for a connection, as the account has none left.
    let account = f.ctx.pace.account(f.config.id);
    let mut taken = Vec::new();
    for _ in 0..account.bulk_allowed() {
        taken.push(account.bulk().await);
    }
    // An account that downloads only headers starts none.
    let mut only_headers = settings.clone();
    only_headers.download = crate::models::DownloadPolicy::Headers;
    drained(only_headers).await.unwrap();
    assert!(!foreground_busy(&f.ctx).await);

    let release = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !foreground_busy(&f.ctx).await {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        drop(taken);
    };
    let (result, ()) = tokio::join!(drained(settings.clone()), release);
    result.unwrap();
    // The message that couldn't be read waits for its next try.
    assert!(!foreground_busy(&f.ctx).await);

    // The server is gone, and every body is to be downloaded again.
    f.server.abort();
    f.ctx
        .db
        .write(|conn| {
            conn.execute("DELETE FROM sync_failures", [])?;
            conn.execute("UPDATE messages SET body_state = 'none'", [])?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(drained(settings).await.is_err());
    assert!(!foreground_busy(&f.ctx).await);

    // One that someone opened counts until it is here or has failed.
    let id = f.ids[0];
    f.ctx
        .db
        .write(move |conn| repo::messages::begin_body_fetch(conn, id))
        .await
        .unwrap();
    assert!(foreground_busy(&f.ctx).await);
    f.ctx
        .db
        .write(move |conn| repo::messages::cancel_body_fetch(conn, id))
        .await
        .unwrap();
    assert!(!foreground_busy(&f.ctx).await);
}

#[tokio::test]
async fn rejected_fetch_does_not_trigger_compatibility_fallback() {
    let (f, mut session) = fixture(Behavior::Denied).await;
    let result = open_second(&f, &mut session).await;
    assert!(
        matches!(result, Err(CoreError::ImapRefused(_))),
        "{result:?}: {:?}",
        f.commands.lock().unwrap()
    );
    assert!(
        f.commands
            .lock()
            .unwrap()
            .iter()
            .all(|(c, line)| *c == 0 && !line.contains("BODY.PEEK[]"))
    );
}

/// The user chose to download only headers, but the settings sent to the
/// worker are older.
#[tokio::test]
async fn texts_download_as_the_stored_settings_say() {
    let (f, session) = fixture(Behavior::Broken).await;
    drop(session);
    let mut config = f.config.clone();
    config.settings.mail_history = MailHistory::All;
    let sent = config.settings.clone();
    config.settings.download = crate::models::DownloadPolicy::Headers;
    crate::db::testutil::store_settings(&f.ctx.db, &config).await;
    let before = f.commands.lock().unwrap().len();
    let (_settings, mut rx) = watch::channel(sent);
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        drain_missing_bodies(&f.ctx, &f.config, &mut rx),
    )
    .await
    .unwrap()
    .unwrap();
    let commands = f.commands.lock().unwrap();
    assert!(commands[before..].is_empty(), "{commands:?}");
}

/// Downloads the texts of two folders, which takes two rounds, and returns the
/// commands of each connection that did. `on_text` runs once, when the first
/// text is asked for.
async fn two_rounds(
    on_text: impl FnOnce(&Arc<pacing::AccountPace>, &watch::Sender<AccountSettings>) + Send + 'static,
) -> Vec<Vec<String>> {
    let (f, session) = fixture(Behavior::Plain).await;
    let mut session = session.unwrap();
    let account_id = f.config.id;
    let second = f
        .ctx
        .db
        .write(move |conn| {
            let id = repo::folders::upsert(conn, account_id, "Plans", Some("/"), None)?;
            repo::folders::set_uid_state(conn, id, Some(7), Some(4))?;
            Ok(repo::folders::get(conn, id)?.unwrap())
        })
        .await
        .unwrap();
    let mut headers = imap::fetch_headers(&mut session, "1:3").await.unwrap();
    // The server has the same three messages in every folder, and mail the
    // account has already isn't stored again.
    for header in &mut headers {
        let own = String::from_utf8_lossy(&header.header_bytes).replace("<fixture-", "<plans-");
        header.header_bytes = own.into_bytes();
    }
    store_headers(
        &f.ctx,
        &f.config,
        &second,
        headers,
        None,
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    drop(session);
    let mut config = f.config.clone();
    config.settings.mail_history = MailHistory::All;
    crate::db::testutil::store_settings(&f.ctx.db, &config).await;
    let from = f.commands.lock().unwrap().last().unwrap().0 + 1;
    let (settings, mut rx) = watch::channel(config.settings.clone());
    let on_text = Mutex::new(Some(on_text));
    let pace = f.ctx.pace.account(account_id);
    *f.meanwhile.lock().unwrap() = Some(Box::new(move |command: &str| {
        if (command.contains("BODY.PEEK[1]") || command.contains("BODY.PEEK[TEXT]"))
            && let Some(on_text) = on_text.lock().unwrap().take()
        {
            on_text(&pace, &settings);
        }
    }));
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        drain_missing_bodies(&f.ctx, &config, &mut rx),
    )
    .await
    .unwrap()
    .unwrap();
    let texts: (i64, i64) = f
        .ctx
        .db
        .read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FILTER (WHERE body_state = 'cached'), COUNT(*) FROM messages",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(texts, (6, 6));
    // Nothing the account downloads in the background is open any more.
    let pace = f.ctx.pace.account(account_id);
    let mut places = Vec::new();
    for _ in 0..pace.bulk_allowed() {
        places.push(
            tokio::time::timeout(std::time::Duration::from_secs(5), pace.bulk())
                .await
                .unwrap(),
        );
    }
    let mut connections: Vec<Vec<String>> = Vec::new();
    for (connection, command) in f.commands.lock().unwrap().iter() {
        let Some(at) = connection.checked_sub(from) else {
            continue;
        };
        connections.resize(connections.len().max(at + 1), Vec::new());
        connections[at].push(command.split_whitespace().nth(1).unwrap().to_owned());
    }
    for commands in &connections {
        assert_eq!(commands.last().unwrap(), "LOGOUT", "{connections:?}");
    }
    connections
}

fn opened(commands: &[String]) -> usize {
    commands.iter().filter(|name| *name == "SELECT").count()
}

/// One round after another signs in once, and signs off when no text is
/// missing any more.
#[tokio::test]
async fn the_next_round_of_texts_goes_on_with_the_connection() {
    let connections = two_rounds(|_, _| ()).await;
    assert_eq!(connections.len(), 1, "{connections:?}");
    assert_eq!(opened(&connections[0]), 2, "{connections:?}");
}

/// Downloads the text of each of `uids` in a round of its own on one
/// connection, and returns how often each round opened the folder.
async fn opened_by_round(behavior: Behavior, uids: &[i64]) -> Vec<usize> {
    let (f, _) = fixture(behavior).await;
    let (_settings, rx) = watch::channel(f.config.settings.clone());
    let mut connection = None;
    let mut rounds = Vec::new();
    for &uid in uids {
        let before = f.commands.lock().unwrap().len();
        let id = f.ids[usize::try_from(uid).unwrap().min(f.ids.len()) - 1];
        let chunk = BodyChunk {
            folder_id: f.folder.id,
            folder_name: f.folder.path.clone(),
            uid_validity: f.folder.uidvalidity,
            items: vec![(id, uid)],
        };
        let persisted = Arc::new(std::sync::atomic::AtomicU64::new(0));
        connection = body_worker(
            f.ctx.clone(),
            f.config.clone(),
            connection,
            Traffic::Little,
            Arc::new(tokio::sync::Mutex::new([chunk].into())),
            persisted.clone(),
            rx.clone(),
        )
        .await
        .unwrap();
        assert!(connection.is_some());
        let here = uid <= f.ids.len() as i64;
        assert_eq!(
            persisted.load(std::sync::atomic::Ordering::Relaxed),
            u64::from(here),
            "{uid}"
        );
        let commands = f.commands.lock().unwrap();
        rounds.push(
            commands[before..]
                .iter()
                .filter(|(_, command)| command.split_whitespace().nth(1) == Some("SELECT"))
                .count(),
        );
    }
    connection.unwrap().sign_off().await;
    rounds
}

/// The next round goes on in the folder that is still open, and opens it again
/// only for mail that came after that.
#[tokio::test]
async fn the_next_round_of_texts_leaves_its_folder_open() {
    assert_eq!(
        opened_by_round(Behavior::Plain, &[3, 1, 2, 4]).await,
        [1, 0, 0, 1]
    );
}

/// A server that doesn't say what the next UID is may not show what came since.
#[tokio::test]
async fn the_next_round_of_texts_opens_a_folder_without_a_next_uid_again() {
    assert_eq!(opened_by_round(Behavior::Broken, &[1, 3]).await, [1, 1]);
}

/// A server can turn down a request that names mail which left a folder since
/// it was opened.
#[tokio::test]
async fn a_refusal_in_a_folder_still_open_is_asked_once_more() {
    assert_eq!(opened_by_round(Behavior::Left, &[1, 2, 3]).await, [1, 1, 0]);
}

/// A connection for texts closes after its round when something else in the
/// account waits for a place, such as the download of older headers.
#[tokio::test]
async fn a_connection_for_texts_makes_room_after_its_round() {
    let connections = two_rounds(|pace, _| {
        let taken = [(); 2].map(|()| futures::executor::block_on(pace.bulk()));
        let pace = pace.clone();
        let mut waiting = Box::pin(async move { pace.bulk().await });
        let mut context = std::task::Context::from_waker(futures::task::noop_waker_ref());
        assert!(waiting.as_mut().poll(&mut context).is_pending());
        tokio::spawn(async move {
            drop(waiting.await);
            drop(taken);
        });
    })
    .await;
    assert_eq!(connections.len(), 2, "{connections:?}");
}

/// The settings may name other folders or less mail, or that nothing is
/// downloaded, so the next round starts over by them.
#[tokio::test]
async fn a_connection_for_texts_closes_when_the_settings_change() {
    let connections = two_rounds(|_, settings| settings.send_modify(|_| ())).await;
    assert_eq!(connections.len(), 2, "{connections:?}");
}

#[tokio::test]
async fn reconnect_authentication_failure_is_returned_without_fetching_body() {
    let (f, mut session) = fixture(Behavior::Reauth).await;
    assert!(matches!(
        open_second(&f, &mut session).await,
        Err(CoreError::Auth(_))
    ));
    assert!(session.is_none());
    assert!(
        !f.commands
            .lock()
            .unwrap()
            .iter()
            .any(|(_, line)| line.contains("BODY.PEEK[]"))
    );
}

#[tokio::test]
async fn changed_uidvalidity_prevents_full_message_fetch() {
    let (f, mut session) = fixture(Behavior::Reset).await;
    let result = open_second(&f, &mut session).await;
    assert!(
        matches!(result, Err(CoreError::Imap(_))),
        "{result:?}: {:?}",
        f.commands.lock().unwrap()
    );
    assert!(session.is_none());
    assert!(
        !f.commands
            .lock()
            .unwrap()
            .iter()
            .any(|(_, line)| line.contains("BODY.PEEK[]"))
    );
}

/// A message the reader waits for whose folder's UIDVALIDITY changed says
/// it couldn't be downloaded, rather than loading until sync finds its
/// new UID (#1116).
#[tokio::test]
async fn changed_uidvalidity_says_the_body_failed() {
    let (f, mut session) = fixture(Behavior::Reset).await;
    let mut events = f.ctx.bus.subscribe();
    let id = f.ids[1];
    crate::sync::body_failures::testing::reader_asked(&f.ctx, f.config.id, vec![id]).await;
    assert!(open_second(&f, &mut session).await.is_err());

    let state = f
        .ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, id)?.unwrap().body_state))
        .await
        .unwrap();
    assert_eq!(state, "none");
    assert_eq!(
        f.ctx.body_failures.recorded(id),
        Some(crate::sync::body_failures::BodyFailure::Failed)
    );
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        told |= matches!(event, CoreEvent::MailUpdated { .. });
    }
    assert!(told, "the reader is told");
}

/// A message moves while its body downloads, so what comes is not stored.
/// It is read again from its new place once that is known, and is given up
/// otherwise. Neither holds up the next message (#1181).
#[tokio::test]
async fn messages_that_move_while_they_download_hold_up_no_other() {
    for (moved, ends) in [("NULL", "none"), ("uid + 10", "cached")] {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::for_tests(dir.path());
        let mail = paths.db_file();
        let core = crate::Core::start_mail_ui_with_credentials(
            paths,
            Arc::new(credentials::DevelopmentFileCredentialStore::new(
                dir.path().join("credentials.json"),
            )),
        )
        .await
        .unwrap();
        let (f, mut session) = fixture_in(core.sync_ctx(), Behavior::Broken).await;
        let more = imap::fetch_headers(session.as_mut().unwrap(), "4:5");
        let more = more.await.unwrap();
        store_headers(&f.ctx, &f.config, &f.folder, more, None, NewHeaders::Insert)
            .await
            .unwrap();
        // The server takes one connection at a time.
        drop(session);
        let messages = f.ctx.db.read(|conn| {
            let mut messages =
                conn.prepare("SELECT id, thread_id FROM messages WHERE uid <= 5 ORDER BY uid")?;
            let messages = messages.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(messages.collect::<rusqlite::Result<Vec<(i64, i64)>>>()?)
        });
        let messages = messages.await.unwrap();
        assert_eq!(messages.len(), 5);
        *f.meanwhile.lock().unwrap() = Some(Box::new(move |line| {
            let uid = line.split_whitespace().nth(3).map(str::parse::<i64>);
            if let Some(Ok(uid @ ..5)) = uid
                && line.contains("BODY.PEEK")
            {
                let conn = rusqlite::Connection::open(&mail).unwrap();
                conn.busy_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                let sql = format!("UPDATE messages SET uid = {moved} WHERE uid = ?1");
                assert_eq!(conn.execute(&sql, [uid]).unwrap(), 1);
            }
        }));
        let (body_tx, bodies) = mpsc::channel(128);
        let worker = tokio::spawn(run_body_fetcher(f.ctx.clone(), f.config.clone(), bodies));
        let handle = AccountHandle::for_test_bodies(f.config.id, body_tx, worker);
        core.handles.write().await.insert(f.config.id, handle);

        let becomes = async |message_id: i64, wanted: &str| {
            let mut state = String::new();
            for _ in 0..500 {
                let now = f.ctx.db.read(move |conn| {
                    Ok(repo::messages::get_row(conn, message_id)?
                        .unwrap()
                        .body_state)
                });
                state = now.await.unwrap();
                if state == wanted {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("message {message_id} is {state} and not {wanted}, moved to {moved}");
        };
        for (_, thread_id) in &messages[..4] {
            core.get_thread(*thread_id).await.unwrap();
        }
        for (message_id, _) in &messages[..4] {
            becomes(*message_id, ends).await;
            let failed = (ends == "none").then_some(BodyFailure::Failed);
            assert_eq!(f.ctx.body_failures.recorded(*message_id), failed);
        }
        let (fifth, thread_id) = messages[4];
        core.get_thread(thread_id).await.unwrap();
        becomes(fifth, "cached").await;
    }
}

/// A message the server says is larger than this app keeps isn't fetched
/// whole when it opens, as its bytes would all be in memory first.
#[tokio::test]
async fn opening_a_message_too_large_to_keep_fetches_none_of_it() {
    let (f, mut session) = fixture(Behavior::Broken).await;
    let id = f.ids[1];
    let size = i64::try_from(crate::MAX_CACHED_MESSAGE_BYTES).unwrap() + 1;
    f.ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET size = ?2 WHERE id = ?1",
                rusqlite::params![id, size],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let error = open_second(&f, &mut session).await.unwrap_err();
    assert!(error.to_string().contains("local safety limit"), "{error}");
    let row = f
        .ctx
        .db
        .read(move |conn| repo::messages::get_row(conn, id))
        .await
        .unwrap()
        .unwrap();
    assert!(row.raw_path.is_none());
    assert!(
        !f.commands
            .lock()
            .unwrap()
            .iter()
            .any(|(_, line)| line.contains("BODY.PEEK[]"))
    );
}

/// Nor is a message cached when the server sends more than it said.
#[tokio::test]
async fn a_body_larger_than_this_app_keeps_is_not_cached() {
    let (f, session) = fixture(Behavior::Broken).await;
    drop(session);
    let id = f.ids[1];
    let uid = f
        .ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET body_state = 'fetching' WHERE id = ?1",
                [id],
            )?;
            Ok(repo::messages::get_row(conn, id)?.unwrap().uid.unwrap())
        })
        .await
        .unwrap();
    let guard = SelectivePersistGuard::Priority {
        folder_id: f.folder.id,
    };
    let raw = vec![0; crate::MAX_CACHED_MESSAGE_BYTES + 1];
    let uid = u32::try_from(uid).unwrap();
    let result = persist_body(&f.ctx, &f.config, id, guard, uid, &raw).await;
    let error = result.unwrap_err();
    assert!(error.to_string().contains("local safety limit"), "{error}");
    let cached =
        std::fs::read_dir(f.ctx.paths.mail_dir(f.config.id)).map_or(0, |files| files.count());
    assert_eq!(cached, 0);
}

// Both legal message/global representations must remain readable even when
// the pinned IMAP parser cannot build a selective plan for one of them.
#[tokio::test]
async fn legal_message_global_variants_remain_readable() {
    for behavior in [Behavior::GlobalLegacy, Behavior::GlobalExtended] {
        let (f, mut session) = fixture(behavior).await;
        open_second(&f, &mut session).await.unwrap();
        let id = f.ids[1];
        f.ctx
            .db
            .read(move |conn| {
                assert_eq!(
                    repo::messages::get_row(conn, id)?.unwrap().body_state,
                    "cached"
                );
                Ok(())
            })
            .await
            .unwrap();
    }
}

/// One whole-message fetch, for the small receipt.
fn assert_only_the_small_receipt_came_whole(f: &Fixture) {
    let commands = f.commands.lock().unwrap().clone();
    let whole: Vec<_> = commands
        .iter()
        .filter(|(_, line)| line.contains("BODY.PEEK[]"))
        .collect();
    assert_eq!(whole.len(), 1, "{commands:?}");
    assert!(whole[0].1.contains("UID FETCH 2 "), "{commands:?}");
}

async fn receipts(f: &Fixture) -> Vec<(String, String, String)> {
    f.ctx
        .db
        .read(|conn| {
            let mut statement = conn.prepare(
                "SELECT original_message_id, recipient, disposition FROM returned_receipts",
            )?;
            Ok(statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn the_background_reads_a_small_read_receipt_whole() {
    let (f, session) = fixture(Behavior::Receipt).await;
    drop(session);
    let items = f
        .ids
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i as i64 + 1))
        .collect();
    let queue = Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from([
        BodyChunk {
            folder_id: f.folder.id,
            folder_name: "INBOX".into(),
            uid_validity: Some(7),
            items,
        },
    ])));
    let persisted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (_settings, rx) = watch::channel(f.config.settings.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        body_worker(
            f.ctx.clone(),
            f.config.clone(),
            None,
            Traffic::Bulk,
            queue,
            persisted.clone(),
            rx,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(persisted.load(std::sync::atomic::Ordering::Relaxed), 3);
    assert_only_the_small_receipt_came_whole(&f);
    assert_eq!(
        receipts(&f).await,
        vec![(
            "plan@example.test".into(),
            "ana@example.test".into(),
            "displayed".into()
        )]
    );
    let ids = f.ids.clone();
    f.ctx
        .db
        .read(move |conn| {
            for id in &ids {
                assert_eq!(
                    repo::messages::get_row(conn, *id)?.unwrap().body_state,
                    "cached"
                );
            }
            // The large one is cached like other mail: its text only.
            assert!(
                repo::messages::get_row(conn, ids[1])?
                    .unwrap()
                    .raw_path
                    .is_some()
            );
            assert!(
                repo::messages::get_row(conn, ids[2])?
                    .unwrap()
                    .raw_path
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn opening_a_small_read_receipt_reads_it_whole() {
    let (f, mut session) = fixture(Behavior::Receipt).await;
    open_second(&f, &mut session).await.unwrap();
    assert_only_the_small_receipt_came_whole(&f);
    assert_eq!(receipts(&f).await.len(), 1);
}

async fn html_bodies(f: &Fixture, ids: Vec<i64>) -> Vec<Option<String>> {
    f.ctx
        .db
        .read(move |conn| {
            ids.iter()
                .map(|id| {
                    Ok(conn.query_row(
                        "SELECT html_body FROM message_bodies WHERE message_id = ?1",
                        [id],
                        |row| row.get(0),
                    )?)
                })
                .collect()
        })
        .await
        .unwrap()
}

/// A server can answer BODY[1.MIME] of a message that is one part with the
/// part's text, which then read as its header and left the HTML undecoded,
/// twice over and its links broken. Such a part is read through the message:
/// its header's fields that say how it is written, and its TEXT.
#[tokio::test]
async fn a_message_of_one_part_reads_through_the_message() {
    let (f, mut session) = fixture(Behavior::WholeBodyMimeIsText).await;
    open_second(&f, &mut session).await.unwrap();
    // The fixture serves one connection at a time, and the worker opens its
    // own.
    drop(session);
    let items = vec![(f.ids[0], 1), (f.ids[2], 3)];
    let queue = Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from([
        BodyChunk {
            folder_id: f.folder.id,
            folder_name: "INBOX".into(),
            uid_validity: Some(7),
            items,
        },
    ])));
    let persisted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (_settings, rx) = watch::channel(f.config.settings.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        body_worker(
            f.ctx.clone(),
            f.config.clone(),
            None,
            Traffic::Bulk,
            queue,
            persisted.clone(),
            rx,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(persisted.load(std::sync::atomic::Ordering::Relaxed), 1);

    for html in html_bodies(&f, vec![f.ids[0], f.ids[1]]).await {
        let html = html.unwrap();
        assert_eq!(
            html.matches("Caf\u{e9} \u{2014} the plan").count(),
            1,
            "{html}"
        );
        assert!(
            html.contains("src=\"https://cdn.example.test/logo.png\""),
            "{html}"
        );
        for raw in ["=3D", "=C3", "Content-Transfer-Encoding"] {
            assert!(!html.contains(raw), "{html}");
        }
    }

    // The file that is all of UID 3 comes as its bytes, read through the
    // message, with a current plan and with one kept before this rule.
    let message_id = f.ids[2];
    let attachment_id = f
        .ctx
        .db
        .read(move |conn| repo::messages::attachment_by_imap_section(conn, message_id, "1"))
        .await
        .unwrap()
        .unwrap();
    let mut active = connect(&f.ctx, &f.config).await.unwrap();
    assert_eq!(
        fetch_attachment(&f.ctx, &mut active, attachment_id)
            .await
            .unwrap()
            .into_bytes(),
        [0, 1, 2, 255]
    );
    f.ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET mime_plan_json = json_remove(
                   json_set(mime_plan_json, '$.version', 4), '$.attachments[0].whole_body')
                 WHERE id = ?1",
                [message_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let plans_before = f
        .commands
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, line)| line.contains("BODYSTRUCTURE"))
        .count();
    assert_eq!(
        fetch_attachment(&f.ctx, &mut active, attachment_id)
            .await
            .unwrap()
            .into_bytes(),
        [0, 1, 2, 255]
    );
    let kept = f
        .ctx
        .db
        .read(move |conn| repo::messages::mime_plan(conn, message_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.version, crate::mime::MIME_PLAN_VERSION);
    assert!(kept.attachments[0].whole_body);

    let commands = f.commands.lock().unwrap().clone();
    assert_eq!(
        commands
            .iter()
            .filter(|(_, line)| line.contains("BODYSTRUCTURE"))
            .count(),
        plans_before + 1,
        "{commands:?}"
    );
    assert!(
        commands.iter().all(|(_, line)| !line.contains(".MIME]")
            && !line.contains("BODY.PEEK[1]")
            && !line.contains("BODY.PEEK[]")),
        "{commands:?}"
    );
    assert_eq!(
        commands
            .iter()
            .filter(|(_, line)| line.contains(
                "(UID BODY.PEEK[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] BODY.PEEK[TEXT])"
            ))
            .count(),
        4,
        "{commands:?}"
    );

    // What the server sends for the part's MIME header is its text.
    let fetched = imap::fetch_content_sections(
        &mut active,
        2,
        &[crate::mime::PartLocation {
            section: "1".into(),
            whole_body: false,
        }],
    )
    .await
    .unwrap();
    assert_eq!(fetched[0].mime_header, QP_HTML.as_bytes());
    assert_eq!(fetched[0].body, QP_HTML.as_bytes());
}

/// Downloads the bodies of `items`, message and UID, as the background does,
/// and says how many it kept.
async fn read_in_background(f: &Fixture, items: Vec<(i64, i64)>) -> u64 {
    let queue = Arc::new(tokio::sync::Mutex::new(std::collections::VecDeque::from([
        BodyChunk {
            folder_id: f.folder.id,
            folder_name: "INBOX".into(),
            uid_validity: Some(7),
            items,
        },
    ])));
    let persisted = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (_settings, rx) = watch::channel(f.config.settings.clone());
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        body_worker(
            f.ctx.clone(),
            f.config.clone(),
            None,
            Traffic::Bulk,
            queue,
            persisted.clone(),
            rx,
        ),
    )
    .await
    .unwrap()
    .unwrap();
    persisted.load(std::sync::atomic::Ordering::Relaxed)
}

/// Outlook sends nothing for an empty plain part. The message reads as its
/// HTML, like one without a plain part.
#[tokio::test]
async fn the_background_reads_the_html_beside_an_empty_plain_part() {
    let (f, session) = fixture(Behavior::NilPlainPart).await;
    drop(session);
    let id = f.ids[0];
    assert_eq!(read_in_background(&f, vec![(id, 1)]).await, 1);

    let html = html_bodies(&f, vec![id]).await.remove(0).unwrap();
    assert!(html.contains("Caf\u{e9} \u{2014} the plan"), "{html}");
    let (state, snippet, text) = f
        .ctx
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT m.body_state, m.snippet, b.text_body
                 FROM messages m JOIN message_bodies b ON b.message_id = m.id
                 WHERE m.id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )?)
        })
        .await
        .unwrap();
    assert_eq!(state, "cached");
    for shown in [&snippet, &text] {
        assert!(shown.contains("Caf\u{e9} \u{2014} the plan"), "{shown}");
    }
    let commands = f.commands.lock().unwrap().clone();
    assert!(
        commands
            .iter()
            .all(|(_, line)| !line.contains("BODY.PEEK[]")),
        "{commands:?}"
    );
}

/// A part with text that doesn't come leaves the message to be read again,
/// rather than kept without that text.
#[tokio::test]
async fn the_background_keeps_no_message_whose_text_did_not_come() {
    let (f, session) = fixture(Behavior::NilPlainPart).await;
    drop(session);
    let id = f.ids[2];
    assert_eq!(read_in_background(&f, vec![(id, 3)]).await, 0);

    let (state, attempts) = f
        .ctx
        .db
        .read(move |conn| {
            Ok((
                repo::messages::get_row(conn, id)?.unwrap().body_state,
                repo::sync_failures::content_attempts(conn, id)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!((state.as_str(), attempts), ("none", 1));
}

/// A message whose only text is empty opens and downloads as an empty one,
/// without asking for the whole message.
#[tokio::test]
async fn a_message_whose_every_text_is_empty_is_kept_as_empty() {
    let (f, mut session) = fixture(Behavior::NilParts).await;
    open_second(&f, &mut session).await.unwrap();
    // The fixture serves one connection at a time.
    drop(session);
    assert_eq!(read_in_background(&f, vec![(f.ids[0], 1)]).await, 1);

    for id in [f.ids[0], f.ids[1]] {
        let (state, attempts, text) = f
            .ctx
            .db
            .read(move |conn| {
                Ok((
                    repo::messages::get_row(conn, id)?.unwrap().body_state,
                    repo::sync_failures::content_attempts(conn, id)?,
                    conn.query_row(
                        "SELECT COALESCE(text_body, '') || COALESCE(html_body, '')
                         FROM message_bodies WHERE message_id = ?1",
                        [id],
                        |row| row.get::<_, String>(0),
                    )?,
                ))
            })
            .await
            .unwrap();
        assert_eq!((state.as_str(), attempts, text.as_str()), ("cached", 0, ""));
    }
    let commands = f.commands.lock().unwrap().clone();
    assert!(
        commands
            .iter()
            .all(|(_, line)| !line.contains("BODY.PEEK[]")),
        "{commands:?}"
    );
}

/// [`fetch_attachments`] for one.
async fn fetch_attachment(
    ctx: &SyncCtx,
    session: &mut Session,
    attachment_id: i64,
) -> Result<FetchedAttachment> {
    let asked = ask_attachment(ctx, session, &mut None, None, attachment_id).await?;
    let mut asked = asked.unwrap();
    let (_, ended) = read_attachment(session, vec![&mut asked]).await;
    ended?;
    Ok(asked.came()?.0)
}

#[test]
fn only_what_comes_within_half_a_second_is_asked_for_ahead() {
    const PHOTO: u64 = 3_000_000;
    // Nobody knows yet, 10 Mbit/s and 100 Mbit/s.
    assert!(!fits_ahead(0, 1, None));
    assert!(!fits_ahead(PHOTO, PHOTO, Some(1_250_000.0)));
    assert!(fits_ahead(200_000, 200_000, Some(1_250_000.0)));
    assert!(fits_ahead(PHOTO, PHOTO, Some(12_500_000.0)));
    assert!(!fits_ahead(2 * PHOTO, PHOTO, Some(12_500_000.0)));
}

/// The pictures of a message are asked for without waiting for each other,
/// after choosing the folder once, and a mail that is opened comes before them.
/// A connection that is lost meanwhile costs none of them, and a server that
/// sends the content of several before it completes the first loses none.
#[tokio::test]
async fn pictures_asked_for_together_wait_for_the_server_once() {
    for lost in [false, true] {
        let (f, session) = fixture(Behavior::Pictures { lost }).await;
        let message_id = f.ids[0];
        let mut session = Some(session.unwrap());
        fetch_bodies_batch(&f.ctx, &f.config, &mut session, &[message_id])
            .await
            .unwrap();
        drop(session);
        let pictures = f.ctx.db.read(move |conn| {
            let mut pictures = conn.prepare(
                "SELECT id, imap_section FROM attachments WHERE message_id = ?1 ORDER BY id",
            )?;
            let pictures = pictures
                .query_map([message_id], |row| {
                    Ok((row.get(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<(i64, String)>>>()?;
            Ok(pictures)
        });
        let pictures = pictures.await.unwrap();
        assert_eq!(pictures.len(), 4);
        let before = f.commands.lock().unwrap().len();

        let (tx, rx) = mpsc::channel(8);
        let mut answers = Vec::new();
        let left = pictures[0].0;
        for (attachment_id, section) in pictures {
            let (complete, answer) = oneshot::channel();
            tx.send(PriorityFetchCmd::Attachment {
                attachment_id,
                complete,
            })
            .await
            .unwrap();
            answers.push((section.parse::<u8>().unwrap(), answer));
        }
        // Nobody waits for this one any more.
        let (complete, _) = oneshot::channel();
        tx.send(PriorityFetchCmd::Attachment {
            attachment_id: left,
            complete,
        })
        .await
        .unwrap();
        tx.send(PriorityFetchCmd::Body(f.ids[1])).await.unwrap();
        drop(tx);
        let reader = run_body_fetcher(f.ctx.clone(), f.config.clone(), rx);
        let reader = tokio::time::timeout(std::time::Duration::from_secs(20), reader);
        reader.await.expect("they wait for each other");
        for (n, answer) in answers {
            let fetched = answer.await.unwrap().unwrap();
            assert_eq!(fetched.into_bytes(), [n; 3000], "lost {lost}");
        }
        let commands = f.commands.lock().unwrap()[before..].to_vec();
        let first = |what| commands.iter().position(|(_, line)| line.contains(what));
        assert!(
            first("UID FETCH 2 ") < first("BODY.PEEK[2]"),
            "{commands:?}"
        );
        let selects = commands.iter().filter(|(_, line)| line.contains("SELECT"));
        assert_eq!(selects.count(), 2 + usize::from(lost), "{commands:?}");
        let pictures = commands
            .iter()
            .filter(|(_, line)| line.contains("UID FETCH 1 ") && line.contains(".MIME]"));
        assert!(lost || pictures.count() == 4, "{commands:?}");
    }
}
