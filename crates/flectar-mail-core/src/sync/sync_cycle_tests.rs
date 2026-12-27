//! End-to-end fixtures for scheduling and IMAP compatibility in one sync cycle.
use super::*;
use crate::db::repo::messages::NewMessage;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::collections::BTreeMap;
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const CERT: &str = include_str!("../../tests/fixtures/tls/server.pem");
const KEY: &str = include_str!("../../tests/fixtures/tls/server-key.pem");

async fn read_line<S: tokio::io::AsyncRead + Unpin>(stream: &mut BufReader<S>) -> String {
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        stream.read_line(&mut line),
    )
    .await
    .expect("client command timed out")
    .expect("client command could not be read");
    line
}

/// The client's next command with its literals read in. A line that ends in
/// `{N}` gets the go-ahead before its N bytes come; one that ends in `{N+}`
/// doesn't (RFC 7888).
async fn read_command<S>(stream: &mut BufReader<S>) -> String
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut command = read_line(stream).await;
    loop {
        let Some((_, size)) = command
            .strip_suffix("}\r\n")
            .and_then(|line| line.rsplit_once('{'))
        else {
            return command;
        };
        let (size, waits) = match size.strip_suffix('+') {
            Some(size) => (size, false),
            None => (size, true),
        };
        let Ok(size) = size.parse::<usize>() else {
            return command;
        };
        if waits {
            stream.write_all(b"+ go ahead\r\n").await.unwrap();
        }
        let mut literal = vec![0; size];
        stream.read_exact(&mut literal).await.unwrap();
        command.push_str(std::str::from_utf8(&literal).unwrap());
        command.push_str(&read_line(stream).await);
    }
}

pub(super) fn tls_acceptor() -> tokio_rustls::TlsAcceptor {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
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
    tokio_rustls::TlsAcceptor::from(Arc::new(config))
}

#[test]
fn uidnext_is_used_only_when_it_is_a_consistent_high_watermark() {
    assert_eq!(
        selected_highest_uid(&imap::SelectedFolder {
            uid_validity: Some(7),
            uid_next: Some(101),
            exists: 2,
            creates_keywords: false,
            permanent_keywords: Vec::new(),
        }),
        Some(100)
    );
    assert_eq!(
        selected_highest_uid(&imap::SelectedFolder {
            uid_validity: Some(7),
            uid_next: Some(2),
            exists: 2,
            creates_keywords: false,
            permanent_keywords: Vec::new(),
        }),
        None
    );
    assert_eq!(
        selected_highest_uid(&imap::SelectedFolder {
            uid_validity: Some(7),
            uid_next: None,
            exists: 2,
            creates_keywords: false,
            permanent_keywords: Vec::new(),
        }),
        None
    );
}

#[tokio::test]
async fn courier_cycle_applies_move_and_downloads_sparse_new_uid_without_uidnext() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let command_log = commands.clone();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream
            .write_all(b"* OK Courier fixture ready\r\n")
            .await
            .unwrap();
        let mut selected = String::new();
        let mut inbox_selects = 0;
        let mut copied = 0;

        loop {
            let command = read_line(&mut stream).await;
            if command.is_empty() {
                break;
            }
            command_log.lock().unwrap().push(command.clone());
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => {
                    format!("* CAPABILITY IMAP4rev1 UIDPLUS\r\n{tag} OK capability\r\n")
                }
                // Without LIST-STATUS, each folder but the Inbox is asked.
                "STATUS" => {
                    assert!(command.contains("\"Archive\""), "{command:?}");
                    format!(
                        "* STATUS \"Archive\" (MESSAGES {copied} UIDNEXT {} UNSEEN {copied} \
                         UIDVALIDITY 7)\r\n{tag} OK status\r\n",
                        88 + copied
                    )
                }
                "SELECT" => {
                    selected = if command.contains("Archive") {
                        "Archive".into()
                    } else {
                        inbox_selects += 1;
                        "INBOX".into()
                    };
                    let exists = if selected == "Archive" {
                        1
                    } else if inbox_selects == 1 {
                        2
                    } else {
                        1
                    };
                    format!(
                        "* FLAGS (\\Seen \\Deleted)\r\n\
                         * {exists} EXISTS\r\n\
                         * OK [UIDVALIDITY 7] valid\r\n\
                         {tag} OK [READ-WRITE] selected\r\n"
                    )
                }
                "UID" if fields[2] == "COPY" => {
                    copied = 1;
                    format!("{tag} OK [COPYUID 7 42 88] COPY completed.\r\n")
                }
                "UID" if fields[2] == "STORE" => format!("{tag} OK stored\r\n"),
                "UID" if fields[2] == "EXPUNGE" => {
                    format!("* 1 EXPUNGE\r\n{tag} OK expunged\r\n")
                }
                "UID" if fields[2] == "SEARCH" => {
                    let hits = if selected == "INBOX" {
                        if command.contains(" SEARCH ALL") {
                            "1000042"
                        } else {
                            // Include the old high UID to reproduce IMAP's
                            // reversed n:* behavior on some servers.
                            "42 1000042"
                        }
                    } else {
                        "88"
                    };
                    format!("* SEARCH {hits}\r\n{tag} OK searched\r\n")
                }
                // The one that moved is gone.
                "UID" if fields[2] == "FETCH" && fields[3] == "42" => {
                    format!("{tag} OK fetched\r\n")
                }
                // The texts come right after the headers.
                "UID" if fields[2] == "FETCH" && command.contains("BODYSTRUCTURE") => format!(
                    "* 1 FETCH (UID {} BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") \
                     NIL NIL \"7BIT\" 5 1))\r\n{tag} OK fetched\r\n",
                    fields[3]
                ),
                "UID" if fields[2] == "FETCH" && command.contains("BODY.PEEK[TEXT]") => {
                    let header = "Content-Type: text/plain; charset=utf-8\r\n\r\n";
                    format!(
                        "* 1 FETCH (UID {} BODY[HEADER.FIELDS (CONTENT-TYPE \
                         CONTENT-TRANSFER-ENCODING)] {{{}}}\r\n{header} BODY[TEXT] {{5}}\r\n\
                         Hello)\r\n{tag} OK fetched\r\n",
                        fields[3],
                        header.len()
                    )
                }
                "UID" if fields[2] == "FETCH" => {
                    assert!(command.contains(" LIST-POST "), "{command:?}");
                    let (uid, message_id, subject) = if selected == "INBOX" {
                        assert_eq!(fields[3], "1000042", "unexpected fetch: {command:?}");
                        (1_000_042, "new-1000042@example.test", "Sparse arrival")
                    } else {
                        assert_eq!(fields[3], "88", "unexpected fetch: {command:?}");
                        (88, "archived@example.test", "Archived message")
                    };
                    let header = format!(
                        "Message-ID: <{message_id}>\r\n\
                         From: sender@example.test\r\n\
                         To: reader@example.test\r\n\
                         Subject: {subject}\r\n\
                         Date: Tue, 22 Sep 2026 12:00:00 +0000\r\n\
                         List-Post: <mailto:users@lists.example>\r\n\
                         Content-Type: text/plain; charset=utf-8\r\n\r\n"
                    );
                    format!(
                        "* 1 FETCH (UID {uid} FLAGS () RFC822.SIZE 200 BODY[HEADER.FIELDS (FROM TO SUBJECT DATE MESSAGE-ID CONTENT-TYPE)] {{{}}}\r\n{header})\r\n{tag} OK fetched\r\n",
                        header.len()
                    )
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command:?}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let paths = Arc::new(Paths::for_tests(dir.path()));
    let db = Db::open(&dir.path().join("mail.db")).unwrap();
    let calendar_db = Db::open_calendar(&dir.path().join("calendar.db")).unwrap();
    let credentials: CredentialStoreHandle = Arc::new(
        credentials::DevelopmentFileCredentialStore::new(dir.path().join("credentials.json")),
    );
    let ctx = SyncCtx::for_tests(db, calendar_db, paths, credentials);
    let (mut config, action_id, inbox_id, archived_message_id) = ctx
        .db
        .write(move |conn| {
            let account_id = repo::accounts::insert(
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
            let inbox_id =
                repo::folders::upsert(conn, account_id, "INBOX", Some("/"), Some(roles::INBOX))?;
            let archive_id = repo::folders::upsert(
                conn,
                account_id,
                "Archive",
                Some("/"),
                Some(roles::ARCHIVE),
            )?;
            repo::folders::set_uid_state(conn, inbox_id, Some(7), None)?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 42)?;
            repo::folders::set_backfill(conn, inbox_id, Some(43), true)?;
            repo::folders::set_uid_state(conn, archive_id, Some(7), None)?;
            repo::folders::set_backfill(conn, archive_id, Some(1), true)?;

            let thread_id = repo::threads::create(conn, account_id, None, "archived message")?;
            let message_id = repo::messages::insert(
                conn,
                &NewMessage {
                    account_id,
                    folder_id: archive_id,
                    uid: None,
                    message_id: Some("archived@example.test".into()),
                    gm_msgid: None,
                    gm_thrid: None,
                    subject: "Archived message".into(),
                    from: Some(Address {
                        name: None,
                        email: "sender@example.test".into(),
                    }),
                    to: Vec::new(),
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    reply_to: Vec::new(),
                    date: 1,
                    internal_date: None,
                    is_read: false,
                    is_starred: false,
                    is_draft: false,
                    is_outgoing: false,
                    is_automated: false,
                    has_attachments: false,
                    size: None,
                    snippet: String::new(),
                    references: Vec::new(),
                    list_unsubscribe: None,
                    list_unsubscribe_post: None,
                    list_id: None,
                    list_post: None,
                    sender_addr: None,
                    sender_verification: SenderVerification::None,
                    receipt_to: Vec::new(),
                    receipt_confirm: false,
                    receipt_handled: false,
                    importance: Default::default(),
                },
                thread_id,
            )?;
            repo::threads::recompute(conn, thread_id)?;
            let action_id = repo::actions::enqueue(
                conn,
                account_id,
                "archive",
                Some(message_id),
                Some(thread_id),
                &serde_json::json!({
                    "srcFolderId": inbox_id,
                    "srcUid": 42,
                    "targetFolderId": archive_id,
                }),
                None,
            )?;
            Ok((
                repo::accounts::get_config(conn, account_id)?.unwrap(),
                action_id,
                inbox_id,
                message_id,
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
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    let mut inbox_baseline = None;
    let remaining = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        run_cycle(
            &ctx,
            &config,
            &mut session,
            &hist_tx,
            &mut inbox_baseline,
            &mut listed_now(),
            CycleMode {
                started: now_ms(),
                cycle: 1,
                foreground_only: false,
                immediate_follow_up: false,
                list_status: false,
                inbox_pushed: PushedChanges::default(),
                folders: FolderSync::default(),
            },
        ),
    )
    .await
    .expect("sync cycle timed out")
    .unwrap();
    assert!(!remaining);
    imap::logout(session).await;
    server.await.unwrap();

    ctx.db
        .read(move |conn| {
            assert_eq!(repo::actions::get(conn, action_id)?.unwrap().state, "done");
            let arrived = repo::messages::by_folder_uid(conn, inbox_id, 1_000_042)?.unwrap();
            let arrived = repo::messages::detail(conn, arrived.id)?;
            assert_eq!(arrived.list_post.as_deref(), Some("users@lists.example"));
            let archived = repo::messages::get_row(conn, archived_message_id)?.unwrap();
            assert_eq!(archived.uid, Some(88));
            Ok(())
        })
        .await
        .unwrap();
    let commands = commands.lock().unwrap();
    let copy = commands
        .iter()
        .position(|command| command.contains(" UID COPY 42 "))
        .unwrap();
    let search = commands
        .iter()
        .position(|command| command.contains(" UID SEARCH UID 43:*"))
        .unwrap();
    assert!(
        copy < search,
        "queued move was not scheduled before Inbox catch-up"
    );
}

/// One cycle against a server without LIST-STATUS in which Lists changed,
/// the Inbox keeping one unread message here. Returns the commands, the
/// Inbox's unread messages only on the server afterwards, and whether the
/// app was told they changed.
async fn count_inbox_without_list_status(inbox_uid_next: u32) -> (Vec<String>, Option<i64>, bool) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let command_log = commands.clone();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        loop {
            let command = read_line(&mut stream).await;
            if command.is_empty() {
                break;
            }
            command_log.lock().unwrap().push(command.clone());
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
                "STATUS" if command.contains("Lists") => format!(
                    "* STATUS Lists (MESSAGES 50 UIDNEXT 51 UNSEEN 4 UIDVALIDITY 7)\r\n\
                     {tag} OK status\r\n"
                ),
                "STATUS" => format!(
                    "* STATUS INBOX (MESSAGES 3 UIDNEXT {inbox_uid_next} UNSEEN 3 UIDVALIDITY 7)\r\n\
                     {tag} OK status\r\n"
                ),
                "SELECT" => {
                    let (exists, uid_next) = if command.contains("Lists") {
                        (50, 51)
                    } else {
                        (3, 10)
                    };
                    format!(
                        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                         * OK [UIDNEXT {uid_next}] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                    )
                }
                "UID" if fields[2] == "FETCH" => {
                    format!("* 1 FETCH (UID 50 FLAGS (\\Seen))\r\n{tag} OK fetched\r\n")
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command:?}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    ctx.db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            crate::db::testutil::seed_message(conn, "sender@example.test", "Kept", false);
            // Lists' history is still downloading, so only the Inbox's
            // count can become known.
            let lists = repo::folders::upsert(conn, account_id, "Lists", Some("/"), None)?;
            repo::folders::set_uid_state(conn, lists, Some(7), Some(51))?;
            repo::folders::set_last_seen_uid(conn, lists, 50)?;
            repo::folders::set_backfill(conn, lists, Some(1), false)?;
            repo::folders::set_server_counts(conn, lists, Some(50), Some(5), None)?;
            Ok(())
        })
        .await
        .unwrap();

    let mut events = ctx.bus.subscribe();
    let mut session = connect(&ctx, &config).await.unwrap();
    let offered = imap::capabilities(&mut session).await.unwrap();
    assert!(!offered.list_status);
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listed_now(),
        CycleMode {
            started: now_ms(),
            cycle: 1,
            foreground_only: false,
            immediate_follow_up: false,
            list_status: offered.list_status,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await
    .unwrap();
    imap::logout(session).await;
    server.await.unwrap();
    let server_only = ctx
        .db
        .read(move |conn| repo::folders::server_only_unseen(conn, &[inbox_id]))
        .await
        .unwrap();
    let told = std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| matches!(event, CoreEvent::ServerOnlyUnreadChanged { .. }));
    let commands = commands.lock().unwrap().clone();
    (commands, server_only, told)
}

#[tokio::test]
async fn without_list_status_the_inbox_is_counted_once_another_folder_is_open() {
    let (commands, server_only, told) = count_inbox_without_list_status(10).await;
    let position = |needle: &str| {
        commands
            .iter()
            .position(|command| command.contains(needle))
            .unwrap_or_else(|| panic!("no {needle}: {commands:?}"))
    };
    // STATUS never asks the selected Inbox: only after Lists is open.
    assert!(position("STATUS \"INBOX\"") > position("SELECT \"Lists\""));
    // Three unread on the server, one of them kept here.
    assert_eq!(server_only, Some(2));
    assert!(told);
}

#[tokio::test]
async fn an_inbox_count_taken_after_new_mail_arrived_is_not_kept() {
    // UIDNEXT moved past what the Inbox's sync saw: the count includes mail
    // that is not here yet.
    let (_, server_only, told) = count_inbox_without_list_status(11).await;
    assert_eq!((server_only, told), (None, false));
}

pub(super) async fn deleted_mail_context(
    port: u16,
) -> (tempfile::TempDir, SyncCtx, AccountConfig, Folder) {
    let dir = tempfile::tempdir().unwrap();
    let credentials: CredentialStoreHandle = Arc::new(
        credentials::DevelopmentFileCredentialStore::new(dir.path().join("credentials.json")),
    );
    let ctx = SyncCtx::for_tests(
        Db::open(&dir.path().join("mail.db")).unwrap(),
        Db::open_calendar(&dir.path().join("calendar.db")).unwrap(),
        Arc::new(Paths::for_tests(dir.path())),
        credentials,
    );
    let (config, folder) = account_with_inbox(&ctx, port).await;
    (dir, ctx, config, folder)
}

/// An account on the server at `port`, with an Inbox whose history is here. As
/// stored it leaves texts on the server, as few of the servers here have any.
async fn account_with_inbox(ctx: &SyncCtx, port: u16) -> (AccountConfig, Folder) {
    let (mut config, folder) = ctx
        .db
        .write(move |conn| {
            let account_id = repo::accounts::insert(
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
                &AccountSettings {
                    download: crate::models::DownloadPolicy::Headers,
                    ..crate::db::testutil::account_settings()
                },
            )?;
            let folder_id =
                repo::folders::upsert(conn, account_id, "INBOX", Some("/"), Some(roles::INBOX))?;
            repo::folders::set_backfill(conn, folder_id, Some(1), true)?;
            Ok((
                repo::accounts::get_config(conn, account_id)?.unwrap(),
                repo::folders::get(conn, folder_id)?.unwrap(),
            ))
        })
        .await
        .unwrap();
    config.settings.download = Default::default();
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
    (config, folder)
}

fn deletion_header(uid: u32, deleted: bool) -> FetchedHeader {
    FetchedHeader {
        uid,
        flags: imap::FetchedFlags { deleted, ..Default::default() },
        internal_date_ms: Some(now_ms()),
        size: None,
        header_bytes: format!("Message-ID: <deletion-{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: reader@example.test\r\nSubject: Message {uid}\r\n\r\n").into_bytes(),
        has_attachments: false,
        mime_plan: None,
    }
}

#[tokio::test]
async fn server_copy_of_a_sent_message_lights_its_paperclip() {
    let (_dir, ctx, config, _) = deleted_mail_context(1).await;
    let account_id = config.id;
    // A message sent from here, stored before the server's copy arrives and
    // without the paperclip.
    let (sent, thread_id, message_id) = ctx
        .db
        .write(move |conn| {
            let id = repo::folders::upsert(conn, account_id, "Sent", Some("/"), Some(roles::SENT))?;
            let thread_id = repo::threads::create(conn, account_id, None, "report")?;
            let message_id = repo::messages::insert(
                conn,
                &NewMessage {
                    account_id,
                    folder_id: id,
                    uid: None,
                    message_id: Some("sent-report@example.test".into()),
                    gm_msgid: None,
                    gm_thrid: None,
                    subject: "Report".into(),
                    from: Some(Address {
                        name: None,
                        email: "reader@example.test".into(),
                    }),
                    to: vec![Address {
                        name: None,
                        email: "colleague@example.test".into(),
                    }],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    reply_to: Vec::new(),
                    date: 1,
                    internal_date: None,
                    is_read: true,
                    is_starred: false,
                    is_draft: false,
                    is_outgoing: true,
                    is_automated: false,
                    has_attachments: false,
                    size: None,
                    snippet: String::new(),
                    references: Vec::new(),
                    list_unsubscribe: None,
                    list_unsubscribe_post: None,
                    list_id: None,
                    list_post: None,
                    sender_addr: None,
                    sender_verification: SenderVerification::None,
                    receipt_to: Vec::new(),
                    receipt_confirm: false,
                    receipt_handled: false,
                    importance: Default::default(),
                },
                thread_id,
            )?;
            repo::threads::recompute(conn, thread_id)?;
            Ok((
                repo::folders::get(conn, id)?.unwrap(),
                thread_id,
                message_id,
            ))
        })
        .await
        .unwrap();
    let plan = crate::mime::MimePlan {
        attachments: vec![crate::mime::PlannedAttachment {
            section: "2".into(),
            filename: Some("report.pdf".into()),
            mime_type: "application/pdf".into(),
            size: 1024,
            content_id: None,
            is_inline: false,
            transfer_encoding: "base64".into(),
            message: None,
            whole_body: false,
        }],
        ..Default::default()
    };
    let header = FetchedHeader {
        uid: 7,
        flags: imap::FetchedFlags { seen: true, ..Default::default() },
        internal_date_ms: Some(now_ms()),
        size: None,
        header_bytes: b"Message-ID: <sent-report@example.test>\r\nFrom: reader@example.test\r\nTo: colleague@example.test\r\nSubject: Report\r\n\r\n".to_vec(),
        has_attachments: true,
        mime_plan: Some(plan),
    };
    let (updated, fresh) =
        store_headers(&ctx, &config, &sent, vec![header], None, NewHeaders::Insert)
            .await
            .unwrap();
    // The list refreshes the thread, and nothing notifies for mail sent here.
    assert_eq!(updated, vec![thread_id]);
    assert!(fresh.is_empty());
    ctx.db
        .read(move |conn| {
            let (has_attachments, uid): (bool, Option<i64>) = conn.query_row(
                "SELECT has_attachments, uid FROM messages WHERE id = ?1",
                [message_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert!(has_attachments);
            assert_eq!(uid, Some(7));
            let attachment_count: i64 = conn.query_row(
                "SELECT attachment_count FROM threads WHERE id = ?1",
                [thread_id],
                |row| row.get(0),
            )?;
            assert_eq!(attachment_count, 1);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn deleted_headers_are_skipped_without_stalling_progress_or_notifying() {
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let folder_id = folder.id;
    let failure_id = ctx
        .db
        .write(move |conn| {
            repo::sync_failures::record_header(conn, folder_id, 42, None, "old parse failure", None)
        })
        .await
        .unwrap();
    let (updated, fresh) = store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(42, true)],
        Some(1),
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    assert!(updated.is_empty());
    assert!(fresh.is_empty());
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::uids_in_folder(conn, folder_id)?.is_empty());
            assert_eq!(
                repo::folders::get(conn, folder_id)?.unwrap().last_seen_uid,
                42
            );
            assert!(repo::sync_failures::get(conn, failure_id)?.is_none());
            let notifications: i64 =
                conn.query_row("SELECT COUNT(*) FROM notification_outbox", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(notifications, 0);
            Ok(())
        })
        .await
        .unwrap();

    // Mixed batches still import and notify for the real arrival.
    let (updated, fresh) = store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(43, false), deletion_header(44, true)],
        Some(1),
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    assert_eq!(updated.len(), 1);
    assert_eq!(fresh, updated);
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::by_folder_uid(conn, folder_id, 43)?.is_some());
            assert!(repo::messages::by_folder_uid(conn, folder_id, 44)?.is_none());
            assert_eq!(
                repo::folders::get(conn, folder_id)?.unwrap().last_seen_uid,
                44
            );
            Ok(())
        })
        .await
        .unwrap();

    // Being in Trash does not imply the IMAP \Deleted flag.
    let account_id = config.id;
    let trash = ctx
        .db
        .write(move |conn| {
            let id =
                repo::folders::upsert(conn, account_id, "Trash", Some("/"), Some(roles::TRASH))?;
            Ok(repo::folders::get(conn, id)?.unwrap())
        })
        .await
        .unwrap();
    let (updated, _) = store_headers(
        &ctx,
        &config,
        &trash,
        vec![deletion_header(45, false)],
        None,
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    assert_eq!(updated.len(), 1);
}

#[tokio::test]
async fn a_blocked_senders_new_mail_goes_to_spam_unannounced() {
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let (account_id, inbox) = (config.id, folder.id);
    let spam = ctx
        .db
        .write(move |conn| {
            let spam =
                repo::folders::upsert(conn, account_id, "Junk", Some("/"), Some(roles::SPAM))?;
            repo::blocked::block(conn, "sender@example.test", 0)?;
            Ok(spam)
        })
        .await
        .unwrap();
    let (updated, fresh) = store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(50, false)],
        Some(1),
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    assert_eq!(updated.len(), 1);
    assert!(fresh.is_empty());
    ctx.db
        .read(move |conn| {
            let (id, folder_id, uid): (i64, Option<i64>, Option<i64>) = conn.query_row(
                "SELECT id, folder_id, uid FROM messages
                 WHERE message_id = 'deletion-50@example.test'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!((folder_id, uid), (Some(spam), None));
            // The server copy moves out of the inbox like Move to spam's.
            let (kind, payload): (String, String) = conn.query_row(
                "SELECT kind, payload FROM pending_actions WHERE message_id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(kind, "spam");
            let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(payload["srcFolderId"], inbox);
            assert_eq!(payload["srcUid"], 50);
            assert_eq!(payload["messageOnly"], true);
            let notifications: i64 =
                conn.query_row("SELECT COUNT(*) FROM notification_outbox", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(notifications, 0);
            Ok(())
        })
        .await
        .unwrap();

    // Once unblocked, their mail arrives as before.
    ctx.db
        .write(|conn| repo::blocked::unblock(conn, "sender@example.test"))
        .await
        .unwrap();
    let (_, fresh) = store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(51, false)],
        Some(1),
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    assert_eq!(fresh.len(), 1);
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::by_folder_uid(conn, inbox, 51)?.is_some());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn rules_sort_new_inbox_mail_and_what_they_file_away_stays_silent() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let (account_id, inbox) = (config.id, folder.id);
    let news = ctx
        .db
        .write(move |conn| {
            let news = repo::folders::upsert(conn, account_id, "News", Some("/"), None)?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(account_id),
                    name: "News".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::Subject,
                        header: String::new(),
                        op: RuleOp::Is,
                        value: "message 60".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: news }],
                    stop: false,
                },
                0,
            )?;
            Ok(news)
        })
        .await
        .unwrap();
    let (updated, fresh) = store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(60, false), deletion_header(61, false)],
        Some(1),
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    assert_eq!(updated.len(), 2);
    // Only the mail the rule left in the Inbox notifies.
    assert_eq!(fresh.len(), 1);
    ctx.db
        .read(move |conn| {
            let filed = repo::messages::get_row(
                conn,
                conn.query_row(
                    "SELECT id FROM messages WHERE message_id = 'deletion-60@example.test'",
                    [],
                    |row| row.get(0),
                )?,
            )?
            .unwrap();
            assert_eq!(filed.folder_id, Some(news));
            let kind: String = conn.query_row(
                "SELECT kind FROM pending_actions WHERE message_id = ?1",
                [filed.id],
                |row| row.get(0),
            )?;
            assert_eq!(kind, "move");
            assert!(repo::messages::by_folder_uid(conn, inbox, 61)?.is_some());
            Ok(())
        })
        .await
        .unwrap();

    // What a history pass finds stays where the server has it.
    let mut old = deletion_header(40, false);
    old.header_bytes = b"Message-ID: <old-40@example.test>\r\nFrom: sender@example.test\r\nSubject: Message 60\r\n\r\n".to_vec();
    store_headers(&ctx, &config, &folder, vec![old], None, NewHeaders::Insert)
        .await
        .unwrap();
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::by_folder_uid(conn, inbox, 40)?.is_some());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_rule_on_the_body_holds_new_mail_until_its_body_comes() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let (account_id, inbox) = (config.id, folder.id);
    let news = ctx
        .db
        .write(move |conn| {
            let news = repo::folders::upsert(conn, account_id, "News", Some("/"), None)?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(account_id),
                    name: "Lists".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::Body,
                        header: String::new(),
                        op: RuleOp::Contains,
                        value: "unsubscribe".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: news }],
                    stop: false,
                },
                0,
            )?;
            Ok(news)
        })
        .await
        .unwrap();
    let (_, fresh) = store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(80, false), deletion_header(81, false)],
        Some(1),
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    // Both wait for their bodies, and so do their notifications.
    assert!(fresh.is_empty());
    let waiting = ctx
        .db
        .read(move |conn| repo::messages::rules_waiting_in(conn, inbox))
        .await
        .unwrap();
    assert_eq!(
        waiting.iter().map(|(_, uid)| *uid).collect::<Vec<_>>(),
        [80, 81]
    );
    let raw = |uid: i64, text: &str| {
        format!(
            "Message-ID: <deletion-{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: reader@example.test\r\nSubject: Message {uid}\r\n\r\n{text}\r\n"
        )
        .into_bytes()
    };
    let guard = SelectivePersistGuard::Background { folder_id: inbox };
    for ((message_id, uid), text) in waiting.iter().zip(["Unsubscribe here", "Hello"]) {
        let stored = persist_body(
            &ctx,
            &config,
            *message_id,
            guard,
            *uid as u32,
            &raw(*uid, text),
        )
        .await
        .unwrap();
        assert!(stored);
    }
    // The one that asks to unsubscribe moved without a word; the other
    // notifies now.
    let (moved, kept) = (waiting[0].0, waiting[1].0);
    ctx.db
        .read(move |conn| {
            let folder_of = |id| -> rusqlite::Result<Option<i64>> {
                conn.query_row(
                    "SELECT folder_id FROM messages WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
            };
            assert_eq!(folder_of(moved)?, Some(news));
            assert_eq!(folder_of(kept)?, Some(inbox));
            let notified: Vec<i64> = conn
                .prepare("SELECT message_id FROM notification_outbox")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            assert_eq!(notified, [kept]);
            assert!(repo::messages::rules_waiting_in(conn, inbox)?.is_empty());
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn reload_removes_deleted_messages_even_outside_flag_window() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let restored = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server_restored = restored.clone();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        loop {
            let command = read_line(&mut stream).await;
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
                "SELECT" => {
                    format!(
                        "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT 1000043] next\r\n{tag} OK selected\r\n"
                    )
                }
                "UID" if fields[2] == "FETCH" => {
                    if command.contains("HEADER.FIELDS") {
                        assert_eq!(fields[3], "41:42");
                        let mut response = String::new();
                        for uid in [41, 42] {
                            let header =
                                String::from_utf8(deletion_header(uid, false).header_bytes)
                                    .unwrap();
                            response.push_str(&format!(
                                "* {uid} FETCH (UID {uid} FLAGS () BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] {{{}}}\r\n{header})\r\n",
                                header.len()
                            ));
                        }
                        response.push_str(&format!("{tag} OK fetched\r\n"));
                        response
                    } else {
                        assert_eq!(fields[3], "999042:1000042");
                        assert!(command.contains("FLAGS"));
                        format!("* 3 FETCH (UID 1000042 FLAGS ())\r\n{tag} OK fetched\r\n")
                    }
                }
                "UID" => {
                    assert_eq!(
                        fields[2], "SEARCH",
                        "sync must not mutate the server: {command}"
                    );
                    let hits = match fields[3..].join(" ").as_str() {
                        // 42 and 43 still exist on the server, but are deleted.
                        "ALL" => "42 43 1000042",
                        "UNDELETED"
                            if server_restored.load(std::sync::atomic::Ordering::SeqCst) =>
                        {
                            "41 42 1000042"
                        }
                        "UNDELETED" => "1000042",
                        "SINCE 1-Oct-2026 UNDELETED" => "1000042",
                        "UID 44:* UNDELETED" => "1000042",
                        other => panic!("unexpected search: {other}"),
                    };
                    format!("* SEARCH {hits}\r\n{tag} OK searched\r\n")
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    // Reproduce a cache populated by an older version (plus an expunged UID).
    store_headers(
        &ctx,
        &config,
        &folder,
        vec![
            deletion_header(41, true),
            deletion_header(42, false),
            deletion_header(43, false),
            deletion_header(44, false),
            deletion_header(1_000_042, false),
        ],
        None,
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    let folder_id = folder.id;
    let account_id = config.id;
    let removed_threads = ctx
        .db
        .write(move |conn| {
            let pending = repo::messages::by_folder_uid(conn, folder_id, 43)?.unwrap();
            repo::actions::enqueue(
                conn,
                account_id,
                "mark_read",
                Some(pending.id),
                pending.thread_id,
                &serde_json::json!({}),
                Some(now_ms() + 60_000),
            )?;
            Ok(vec![
                repo::messages::by_folder_uid(conn, folder_id, 42)?
                    .unwrap()
                    .thread_id
                    .unwrap(),
                repo::messages::by_folder_uid(conn, folder_id, 44)?
                    .unwrap()
                    .thread_id
                    .unwrap(),
            ])
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    imap::select(&mut session, "INBOX").await.unwrap();
    assert_eq!(
        imap::uid_search_all(&mut session).await.unwrap(),
        [42, 43, 1_000_042]
    );
    assert_eq!(
        imap::uid_search_since(
            &mut session,
            chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap()
        )
        .await
        .unwrap(),
        [1_000_042]
    );
    assert_eq!(
        imap::uid_search_after(&mut session, 43).await.unwrap(),
        [1_000_042]
    );
    let mut events = ctx.bus.subscribe();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    // A manual reload on cycle 1 must not wait for the periodic fifth cycle.
    run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listed_now(),
        CycleMode {
            started: now_ms(),
            cycle: 1,
            foreground_only: true,
            immediate_follow_up: false,
            list_status: false,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await
    .unwrap();
    let CoreEvent::MailUpdated { mut thread_ids } = events.try_recv().unwrap() else {
        panic!("expected list refresh after removing deleted messages");
    };
    thread_ids.sort_unstable();
    let mut expected = removed_threads.clone();
    expected.sort_unstable();
    assert_eq!(thread_ids, expected);
    // The Inbox pass caught up, which the app shows as the last check.
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::AccountCaughtUp { account_id: caught_up, .. } if caught_up == account_id
    ));
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::by_folder_uid(conn, folder_id, 42)?.is_none());
            assert!(repo::messages::by_folder_uid(conn, folder_id, 44)?.is_none());
            assert!(
                repo::messages::by_folder_uid(conn, folder_id, 43)?.is_some(),
                "pending local actions must survive reconciliation"
            );
            assert!(repo::messages::by_folder_uid(conn, folder_id, 1_000_042)?.is_some());
            for tid in removed_threads {
                let count: i64 =
                    conn.query_row("SELECT COUNT(*) FROM threads WHERE id = ?1", [tid], |row| {
                        row.get(0)
                    })?;
                assert_eq!(count, 0, "empty threads must be removed");
            }
            Ok(())
        })
        .await
        .unwrap();
    // Repeated reloads are idempotent.
    reconcile_mailbox(&ctx, &config, &mut session, &folder)
        .await
        .unwrap();
    assert!(events.try_recv().is_err());

    // Clearing \Deleted preserves UID and UIDNEXT. Recover both a removed
    // cached message and one skipped during its initial download.
    restored.store(true, std::sync::atomic::Ordering::SeqCst);
    run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listed_now(),
        CycleMode {
            started: now_ms(),
            cycle: 2,
            foreground_only: true,
            immediate_follow_up: false,
            list_status: false,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await
    .unwrap();
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::MailUpdated { .. }
    ));
    assert!(matches!(
        events.try_recv().unwrap(),
        CoreEvent::AccountCaughtUp { .. }
    ));
    assert!(
        events.try_recv().is_err(),
        "restoration must not emit MailNew"
    );
    ctx.db
        .read(move |conn| {
            for uid in [41, 42] {
                assert!(repo::messages::by_folder_uid(conn, folder_id, uid)?.is_some());
            }
            assert_eq!(
                repo::folders::get(conn, folder_id)?.unwrap().last_seen_uid,
                1_000_042
            );
            let notifications: i64 =
                conn.query_row("SELECT COUNT(*) FROM notification_outbox", [], |row| {
                    row.get(0)
                })?;
            assert_eq!(notifications, 0);
            Ok(())
        })
        .await
        .unwrap();
    imap::logout(session).await;
    server.await.unwrap();
}

/// The oldest of three messages and the newest, an invitation, are moved on
/// another device, while the one between them stays. The older one doesn't
/// show the event of the invitation, and no number is given twice.
#[tokio::test]
async fn mail_moved_with_an_invitation_does_not_show_its_event() {
    // Both to one folder, or each to its own, of which the older one's is
    // synced first.
    moved_with_an_invitation(&["older", "invitation"], &[]).await;
    moved_with_an_invitation(&["older"], &["invitation"]).await;
}

async fn moved_with_an_invitation(
    to_archive: &'static [&'static str],
    to_trash: &'static [&'static str],
) {
    // The folders, each with its mail in the order of the UIDs.
    let all: &[&str] = &["older", "stays", "invitation"];
    let mailboxes: [(&str, &[&str]); 3] = [("INBOX", all), ("Archive", &[]), ("Trash", &[])];
    let mailboxes = Arc::new(Mutex::new(mailboxes));
    let served = mailboxes.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut selected = 0;
    let server = serve(listener, Arc::default(), move |command, fields| {
        let tag = fields[0];
        let mailboxes = served.lock().unwrap();
        // Mail that leaves the Inbox doesn't change its UIDNEXT.
        let uid_next = |index: usize| match index {
            0 => all.len() + 1,
            _ => mailboxes[index].1.len() + 1,
        };
        // Each message `set` names, as its number, UID and name. Mail that
        // stays in the Inbox keeps its UID.
        let held = |set: &str| {
            let (first, last) = set.split_once(':').unwrap_or((set, set));
            let first: usize = first.parse().unwrap();
            let last = last.parse().unwrap_or(usize::MAX);
            mailboxes[selected]
                .1
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    let place = match selected {
                        0 => all.iter().position(|there| there == name).unwrap(),
                        _ => index,
                    };
                    (index + 1, place + 1, *name)
                })
                .filter(|(_, uid, _)| (first..=last).contains(uid))
                .collect::<Vec<_>>()
        };
        match (fields[1], fields.get(2).copied()) {
            ("LOGIN", _) => format!("{tag} OK logged in\r\n"),
            ("CAPABILITY", _) => {
                format!("* CAPABILITY IMAP4rev1 LIST-STATUS\r\n{tag} OK capability\r\n")
            }
            ("LIST", _) => {
                let mut reply = String::new();
                for (index, (path, mail)) in mailboxes.iter().enumerate() {
                    let count = mail.len();
                    reply.push_str(&format!(
                        "* LIST () \"/\" {path}\r\n* STATUS {path} (MESSAGES {count} UIDNEXT {} \
                         UNSEEN {count} UIDVALIDITY 7)\r\n",
                        uid_next(index)
                    ));
                }
                format!("{reply}{tag} OK listed\r\n")
            }
            ("SELECT", Some(path)) => {
                selected = mailboxes
                    .iter()
                    .position(|(name, _)| path.contains(name))
                    .unwrap();
                format!(
                    "* {} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT {}] next\r\n\
                     {tag} OK [READ-WRITE] selected\r\n",
                    mailboxes[selected].1.len(),
                    uid_next(selected)
                )
            }
            ("UID", Some("SEARCH")) => {
                let found: String = held(if fields[3] == "UID" { fields[4] } else { "1:*" })
                    .iter()
                    .map(|(_, uid, _)| format!(" {uid}"))
                    .collect();
                format!("* SEARCH{found}\r\n{tag} OK searched\r\n")
            }
            ("UID", Some("FETCH")) => {
                let date = chrono::Utc::now().format("%d-%b-%Y %H:%M:%S +0000");
                let mut reply = String::new();
                for (number, uid, name) in fields[3].split(',').flat_map(held) {
                    if command.contains("HEADER.FIELDS") {
                        let header = format!(
                            "Message-ID: <{name}@example.test>\r\nFrom: sender@example.test\r\n\
                             To: reader@example.test\r\nSubject: {name}\r\n\r\n"
                        );
                        reply.push_str(&format!(
                            "* {number} FETCH (UID {uid} FLAGS () INTERNALDATE \"{date}\" \
                             RFC822.SIZE 200 BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] \
                             {{{}}}\r\n{header})\r\n",
                            header.len()
                        ));
                    } else {
                        reply.push_str(&format!("* {number} FETCH (UID {uid} FLAGS ())\r\n"));
                    }
                }
                format!("{reply}{tag} OK fetched\r\n")
            }
            _ => panic!("unexpected command {command:?}"),
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let core = crate::Core::start_mail_ui_with_credentials(
        Paths::for_tests(temp.path()),
        Arc::new(credentials::DevelopmentFileCredentialStore::new(
            temp.path().join("credentials.json"),
        )),
    )
    .await
    .unwrap();
    let ctx = core.sync_ctx();
    let (config, _) = account_with_inbox(&ctx, port).await;
    let account_id = config.id;
    ctx.db
        .write(move |conn| {
            for (path, role) in [("Archive", roles::ARCHIVE), ("Trash", roles::TRASH)] {
                let id = repo::folders::upsert(conn, account_id, path, Some("/"), Some(role))?;
                repo::folders::set_backfill(conn, id, Some(1), true)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    let mut baseline = None;
    let mut check = async |cycle| {
        let (hist_tx, _hist_rx) = mpsc::channel(1);
        let mut immediate_follow_up = false;
        while run_cycle(
            &ctx,
            &config,
            &mut session,
            &hist_tx,
            &mut baseline,
            &mut listed_now(),
            CycleMode {
                started: now_ms(),
                cycle,
                foreground_only: false,
                immediate_follow_up,
                list_status: true,
                inbox_pushed: PushedChanges::default(),
                folders: FolderSync::default(),
            },
        )
        .await
        .unwrap()
        {
            immediate_follow_up = true;
        }
    };
    // Each message's folder, name and number, in the order of the numbers.
    let shown = async || {
        core.db
            .read(|conn| {
                Ok(conn
                    .prepare(
                        "SELECT f.path, m.subject, m.id FROM messages m
                         JOIN folders f ON f.id = m.folder_id ORDER BY m.id",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<Vec<(String, String, i64)>>>()?)
            })
            .await
            .unwrap()
    };

    check(1).await;
    let before = shown().await;
    let names: Vec<_> = before.iter().map(|(_, name, _)| name.as_str()).collect();
    assert_eq!(names, all);
    let invitation = before[2].2;
    crate::sync::ingest::store_calendar_events(
        &ctx,
        account_id,
        vec![(
            invitation,
            vec![
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
                 UID:planning@example.test\r\nDTSTART:20270120T090000Z\r\n\
                 DTEND:20270120T100000Z\r\nSUMMARY:Planning\r\n\
                 ORGANIZER:mailto:sender@example.test\r\n\
                 ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:reader@example.test\r\n\
                 END:VEVENT\r\nEND:VCALENDAR\r\n"
                    .into(),
            ],
        )],
        crate::sync::ingest::Arrival::Received,
    )
    .await
    .unwrap();
    assert!(core.invitation_card(invitation).await.unwrap().is_some());

    *mailboxes.lock().unwrap() = [
        ("INBOX", &["stays"]),
        ("Archive", to_archive),
        ("Trash", to_trash),
    ];
    check(2).await;
    let after = shown().await;
    assert_eq!(after.len(), 3);
    for (path, name, id) in after {
        let place = match name.as_str() {
            "stays" => "INBOX",
            moved if to_archive.contains(&moved) => "Archive",
            _ => "Trash",
        };
        assert_eq!(path, place, "{name}");
        if name != "invitation" {
            assert!(core.invitation_card(id).await.unwrap().is_none(), "{name}");
        }
        let given = before.iter().any(|row| row.2 == id);
        assert_eq!(given, name == "stays", "{name} has the number {id}");
    }
    imap::logout(session).await;
    server.await.unwrap();
}

/// A message that is older than the mail history goes into a folder that was
/// never read. It opens there after the folder's first sync, which brings the
/// folder's recent mail as ever, and nothing twice. If the folder was made anew
/// meanwhile, its mail waits to be matched instead. Both also hold when the
/// check read its list of folders before the move.
#[tokio::test]
async fn an_old_message_opens_in_the_new_folder_it_moved_to() {
    for made_anew in [false, true] {
        for listed_before in [false, true] {
            old_message_in_a_new_folder(made_anew, listed_before).await;
        }
    }
}

async fn old_message_in_a_new_folder(made_anew: bool, listed_before: bool) {
    // The UIDVALIDITY of the new folder, and its mail by UID.
    type NewFolder = (u32, Vec<(u32, &'static str)>);
    let new_folder: Arc<Mutex<NewFolder>> = Arc::new(Mutex::new((9, Vec::new())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let served = new_folder.clone();
    let mut in_inbox = true;
    let server = serve(listener, Arc::default(), move |command, fields| {
        let tag = fields[0];
        let (validity, mail) = &mut *served.lock().unwrap();
        match (fields[1], fields.get(2).copied()) {
            ("LOGIN", _) => format!("{tag} OK logged in\r\n"),
            ("CAPABILITY", _) => {
                format!("* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n{tag} OK capability\r\n")
            }
            ("SELECT", Some(path)) => {
                in_inbox = path.contains("INBOX");
                let (count, validity, next) = match in_inbox {
                    true => (1, 7, 6),
                    false => (mail.len(), *validity, mail.last().unwrap().0 + 1),
                };
                format!(
                    "* {count} EXISTS\r\n* OK [UIDVALIDITY {validity}] valid\r\n\
                     * OK [UIDNEXT {next}] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                )
            }
            ("UID", Some("MOVE")) => {
                assert!(in_inbox && fields[3] == "5", "{command:?}");
                mail.push((1, "old"));
                format!("* OK [COPYUID {validity} 5 1] moved\r\n* 1 EXPUNGE\r\n{tag} OK moved\r\n")
            }
            ("UID", Some("SEARCH")) => {
                assert!(!in_inbox && fields[3] == "SINCE", "{command:?}");
                let recent = mail.iter().filter(|(_, name)| *name != "old");
                let recent: String = recent.map(|(uid, _)| format!(" {uid}")).collect();
                format!("* SEARCH{recent}\r\n{tag} OK searched\r\n")
            }
            ("UID", Some("FETCH")) => {
                assert!(!in_inbox, "{command:?}");
                let uid: u32 = fields[3].parse().unwrap();
                let (_, name) = mail.iter().find(|(there, _)| *there == uid).unwrap();
                let reply = if command.contains("BODYSTRUCTURE") && !command.contains("FLAGS") {
                    "BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \
                     \"7BIT\" 5 1)"
                        .to_owned()
                } else if command.contains("BODY.PEEK[TEXT]") {
                    let header = "Content-Type: text/plain; charset=utf-8\r\n\r\n";
                    format!(
                        "BODY[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] {{{}}}\r\n\
                         {header} BODY[TEXT] {{5}}\r\nHello",
                        header.len()
                    )
                } else {
                    let header = format!(
                        "Message-ID: <{name}@example.test>\r\nFrom: sender@example.test\r\n\
                         To: reader@example.test\r\nSubject: {name}\r\n\r\n"
                    );
                    let date = chrono::Utc::now().format("%d-%b-%Y %H:%M:%S +0000");
                    format!(
                        "FLAGS () INTERNALDATE \"{date}\" RFC822.SIZE 200 \
                         BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] {{{}}}\r\n{header}",
                        header.len()
                    )
                };
                format!("* 1 FETCH (UID {uid} {reply})\r\n{tag} OK fetched\r\n")
            }
            _ => panic!("unexpected command {command:?}"),
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let core = crate::Core::start_mail_ui_with_credentials(
        Paths::for_tests(temp.path()),
        Arc::new(credentials::DevelopmentFileCredentialStore::new(
            temp.path().join("credentials.json"),
        )),
    )
    .await
    .unwrap();
    let ctx = core.sync_ctx();
    let (config, inbox) = account_with_inbox(&ctx, port).await;
    let account_id = config.id;
    store_history(&ctx, account_id, MailHistory::OneMonth).await;
    let two_years_ago = now_ms() - 2 * 365 * 24 * 60 * 60 * 1000;
    let old = FetchedHeader {
        internal_date_ms: Some(two_years_ago),
        ..deletion_header(5, false)
    };
    store_headers(&ctx, &config, &inbox, vec![old], None, NewHeaders::Insert)
        .await
        .unwrap();
    let inbox_id = inbox.id;
    let (old, folder_id) = ctx
        .db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(6))?;
            let old = repo::messages::by_uids(conn, inbox_id, &[5])?[&5];
            let folder = repo::folders::upsert(conn, account_id, "2024", Some("/"), None)?;
            Ok((old, folder))
        })
        .await
        .unwrap();
    let folder = || {
        ctx.db
            .read(move |conn| Ok(repo::folders::get(conn, folder_id)?.unwrap()))
    };
    let before = folder().await.unwrap();

    core.perform_action(crate::models::PerformActionArgs {
        kind: crate::models::ActionKind::Move,
        target: crate::models::ActionTarget::Messages(vec![old]),
        params: Some(crate::models::ActionParams {
            target_folder_id: Some(folder_id),
            ..Default::default()
        }),
    })
    .await
    .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    crate::queue::execute_due(&ctx, &config, &mut session, None)
        .await
        .unwrap();
    assert_eq!(stored_uids(&ctx, folder_id).await, [1]);

    // Another device puts a recent message there before the folder is read.
    *new_folder.lock().unwrap() = match made_anew {
        false => (9, vec![(1, "old"), (2, "recent")]),
        true => (10, vec![(1, "recent"), (2, "old")]),
    };
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    let listed = match listed_before {
        true => before,
        false => folder().await.unwrap(),
    };
    sync_folder(
        &ctx,
        &config,
        &mut session,
        &listed,
        NO_CHECK,
        &hist_tx,
        &mut None,
    )
    .await
    .unwrap();
    let synced = folder().await.unwrap();
    assert_eq!(
        (synced.last_seen_uid, synced.backfill_cursor),
        (2, Some(3)),
        "{made_anew}"
    );
    assert!(!synced.backfill_done);
    bounded_history_backfill(&ctx, &config, &mut session, &synced, MailHistory::OneMonth)
        .await
        .unwrap();
    assert!(folder().await.unwrap().backfill_done);

    // Somebody opens the old message.
    let opened = ctx
        .db
        .write(move |conn| repo::messages::begin_body_fetch(conn, old));
    assert!(opened.await.unwrap());
    let mut session = Some(session);
    fetch_bodies_batch(&ctx, &config, &mut session, &[old])
        .await
        .unwrap();
    let kept = ctx.db.read(move |conn| {
        let row = repo::messages::get_row(conn, old)?.unwrap();
        let (all, waiting) = conn.query_row(
            "SELECT count(*), sum(relink_pending) FROM messages",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )?;
        Ok((row.uid, row.body_state, all, waiting))
    });
    let (uid, body, all, waiting) = kept.await.unwrap();
    assert_eq!(all, 2);
    if made_anew {
        assert_eq!((uid, waiting), (None, 1), "{listed_before}");
        assert_eq!(stored_uids(&ctx, folder_id).await, [1]);
    } else {
        assert_eq!((uid, waiting), (Some(1), 0));
        assert_eq!(body, "cached");
        assert_eq!(stored_uids(&ctx, folder_id).await, [1, 2]);
    }
    imap::logout(session.unwrap()).await;
    server.await.unwrap();
}

/// A server that turns every search down, as one whose search index broke
/// does, and opens INBOX with three messages up to UID 44.
async fn refusing_search_server() -> (u16, tokio::task::JoinHandle<()>) {
    server_answering_search("NO [SERVERBUG] Internal error occurred", "", 45).await
}

/// The same server with this answer to each search, after `found`, and with
/// `next` as its UIDNEXT.
async fn server_answering_search(
    answer: &'static str,
    found: &'static str,
    next: u32,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        loop {
            let command = read_line(&mut stream).await;
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
                "SELECT" => format!(
                    "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT {next}] next\r\n{tag} OK selected\r\n"
                ),
                "UID" if fields[2] == "SEARCH" => {
                    format!("{found}{tag} {answer}\r\n")
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });
    (port, server)
}

/// A search the server turns down says nothing of what the folder holds, so
/// the mail kept here stays, and every search the sync runs reports the
/// refusal (#939).
#[tokio::test]
async fn a_refused_search_removes_no_mail() {
    let (port, server) = refusing_search_server().await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    store_headers(
        &ctx,
        &config,
        &folder,
        vec![
            deletion_header(42, false),
            deletion_header(43, false),
            deletion_header(44, false),
        ],
        None,
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    imap::select(&mut session, "INBOX").await.unwrap();

    let reconciled = reconcile_mailbox(&ctx, &config, &mut session, &folder).await;
    let folder_id = folder.id;
    let kept = ctx
        .db
        .read(move |conn| repo::messages::uids_in_folder(conn, folder_id))
        .await
        .unwrap();
    assert_eq!(kept.len(), 3, "a refused search must not remove mail");
    assert!(
        matches!(reconciled, Err(CoreError::ImapRefused(_))),
        "{reconciled:?}"
    );
    let since = chrono::NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
    for result in [
        imap::uid_search_all(&mut session).await,
        imap::uid_search_undeleted(&mut session).await,
        imap::uid_search_after(&mut session, 42).await,
        imap::uid_search_since(&mut session, since).await,
        imap::uid_search_header(&mut session, "Message-ID", "<deletion-42@example.test>").await,
    ] {
        assert!(
            matches!(result, Err(CoreError::ImapRefused(_))),
            "{result:?}"
        );
    }
    imap::logout(session).await;
    server.await.unwrap();
}

/// A folder with the messages 1 to 450, of which the server has 44 left.
async fn much_mail_gone() -> (
    tempfile::TempDir,
    SyncCtx,
    AccountConfig,
    Folder,
    Session,
    tokio::task::JoinHandle<()>,
) {
    let (port, server) = server_answering_search("OK searched", "* SEARCH 44\r\n", 451).await;
    let (dir, ctx, config, mut folder) = deleted_mail_context(port).await;
    folder.backfill_cursor = Some(1);
    let headers = (1..=450).map(|uid| deletion_header(uid, false)).collect();
    store_headers(&ctx, &config, &folder, headers, None, NewHeaders::Insert)
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    imap::select(&mut session, "INBOX").await.unwrap();
    (dir, ctx, config, folder, session, server)
}

/// How many messages and conversations are here, and how many conversations
/// have none left.
async fn mail_and_threads(ctx: &SyncCtx) -> (i64, i64, i64) {
    ctx.db
        .write(|conn| {
            Ok(conn.query_row(
                "SELECT (SELECT COUNT(*) FROM messages), (SELECT COUNT(*) FROM threads),
                        (SELECT COUNT(*) FROM threads t WHERE NOT EXISTS
                            (SELECT 1 FROM messages m WHERE m.thread_id = t.id))",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?)
        })
        .await
        .unwrap()
}

/// What the user does isn't held up until all the mail that is gone from the
/// server is removed here, and the lists show no conversation without mail (#2202).
#[tokio::test]
async fn a_save_gets_in_while_much_mail_is_removed() {
    let (_dir, ctx, config, folder, mut session, server) = much_mail_gone().await;
    let folder_id = folder.id;
    // One has work of its own queued.
    ctx.db
        .write(move |conn| {
            let busy = repo::messages::by_folder_uid(conn, folder_id, 7)?
                .unwrap()
                .id;
            let none = serde_json::json!({});
            repo::actions::enqueue(conn, 1, "archive", Some(busy), None, &none, None)?;
            Ok(())
        })
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let between = async {
        let mut told = Vec::new();
        let mut seen = None;
        while told.len() < 3 {
            if let CoreEvent::MailUpdated { thread_ids } = events.recv().await.unwrap() {
                told.push(thread_ids.len());
            }
            if seen.is_none() {
                seen = Some(mail_and_threads(&ctx).await);
            }
        }
        (told, seen.unwrap())
    };
    let removed = reconcile_mailbox(&ctx, &config, &mut session, &folder);
    let (removed, (told, seen)) = tokio::join!(removed, between);
    removed.unwrap();
    // The first 200 hold the one that has to wait.
    assert_eq!(told, [199, 200, 49]);
    assert!(seen.0 > 2, "{seen:?}");
    assert_eq!((seen.0, 0), (seen.1, seen.2));
    assert_eq!(mail_and_threads(&ctx).await, (2, 2, 0));
    assert_eq!(stored_uids(&ctx, folder_id).await, [7, 44]);
    imap::logout(session).await;
    server.await.unwrap();
}

/// A removal that stops midway, as when the app quits, is finished by the next
/// comparison.
#[tokio::test]
async fn a_removal_cut_short_is_finished_later() {
    let (_dir, ctx, config, folder, mut session, server) = much_mail_gone().await;
    let mut events = ctx.bus.subscribe();
    tokio::select! {
        biased;
        _ = events.recv() => {}
        _ = reconcile_mailbox(&ctx, &config, &mut session, &folder) => {
            panic!("the removal was over before it told of any");
        }
    }
    let (left, threads, empty) = mail_and_threads(&ctx).await;
    assert!((2..450).contains(&left), "{left}");
    assert_eq!((threads, empty), (left, 0));
    reconcile_mailbox(&ctx, &config, &mut session, &folder)
        .await
        .unwrap();
    assert_eq!(stored_uids(&ctx, folder.id).await, [44]);
    imap::logout(session).await;
    server.await.unwrap();
}

/// A folder the server made anew meanwhile has other mail under these UIDs.
#[tokio::test]
async fn a_removal_leaves_a_folder_made_anew_alone() {
    let (_dir, ctx, _, folder, session, server) = much_mail_gone().await;
    let folder_id = folder.id;
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE folders SET uidvalidity = COALESCE(uidvalidity, 0) + 1 WHERE id = ?1",
                [folder_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let gone = ctx
        .db
        .read(move |conn| repo::messages::uids_in_folder(conn, folder_id));
    let gone = gone.await.unwrap();
    remove_in_portions(&ctx, &folder, gone).await.unwrap();
    assert_eq!(mail_and_threads(&ctx).await.0, 450);
    imap::logout(session).await;
    server.await.unwrap();
}

/// The same for mail that lost its UIDs and is nowhere on the server. Its
/// files go with it.
#[tokio::test]
async fn much_unlinked_mail_is_dropped_in_portions() {
    let (port, server) = server_answering_search("OK searched", "* SEARCH\r\n", 451).await;
    let (dir, ctx, config, folder) = deleted_mail_context(port).await;
    let headers = (1..=450).map(|uid| deletion_header(uid, false)).collect();
    store_headers(&ctx, &config, &folder, headers, None, NewHeaders::Insert)
        .await
        .unwrap();
    let file = dir.path().join("original.eml");
    std::fs::write(&file, "original").unwrap();
    let (folder_id, path) = (folder.id, file.to_string_lossy().into_owned());
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE folders SET backfill_cursor = 1, backfill_done = 1, role = 'inbox'
                 WHERE id = ?1",
                [folder_id],
            )?;
            let first = repo::messages::by_folder_uid(conn, folder_id, 1)?
                .unwrap()
                .id;
            conn.execute(
                "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                rusqlite::params![first, path],
            )?;
            conn.execute("UPDATE messages SET uid = NULL, relink_pending = 1", [])?;
            // This one is written on here, and stays as a draft.
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [first + 1],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let mut session = Some(connect(&ctx, &config).await.unwrap());
    settle_unlinked_mail(&ctx, &config, &mut session, &Default::default())
        .await
        .unwrap();
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::MailUpdated { thread_ids } = event {
            told.push(thread_ids.len());
        }
    }
    assert_eq!(told, [200, 49, 200]);
    assert_eq!(mail_and_threads(&ctx).await, (1, 1, 0));
    assert!(!file.exists());
    imap::logout(session.unwrap()).await;
    server.await.unwrap();
}

/// Another device deletes two drafts, or edits them, which gives them new UIDs.
/// The one written on here stays, as a draft of this device alone, unless it is
/// in Trash.
#[tokio::test]
async fn a_draft_written_on_here_outlives_its_copy_on_the_server() {
    for thrown_away in [false, true] {
        a_draft_loses_its_copy(thrown_away).await;
    }
}

async fn a_draft_loses_its_copy(thrown_away: bool) {
    let (port, server) = server_answering_search("OK searched", "* SEARCH 44\r\n", 45).await;
    let (_dir, ctx, config, mut folder) = deleted_mail_context(port).await;
    folder.backfill_cursor = Some(1);
    let headers = [42, 43, 44].map(|uid| deletion_header(uid, false));
    let insert = NewHeaders::Insert;
    store_headers(&ctx, &config, &folder, headers.into(), None, insert)
        .await
        .unwrap();
    let folder_id = folder.id;
    let written = ctx
        .db
        .write(move |conn| {
            conn.execute("UPDATE messages SET is_draft = 1", [])?;
            if thrown_away {
                conn.execute("UPDATE folders SET role = 'trash'", [])?;
            }
            let written = repo::messages::by_folder_uid(conn, folder_id, 42)?
                .unwrap()
                .id;
            conn.execute(
                "INSERT INTO drafts_meta (message_id) VALUES (?1)",
                [written],
            )?;
            // It was in another folder once.
            let from = serde_json::json!({"srcUid": 7});
            let id = repo::actions::enqueue(conn, 1, "move", Some(written), None, &from, None)?;
            repo::actions::set_state(conn, id, "done", None)?;
            Ok(written)
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    imap::select(&mut session, "INBOX").await.unwrap();
    reconcile_mailbox(&ctx, &config, &mut session, &folder)
        .await
        .unwrap();
    let kept = ctx.db.read(|conn| {
        let mut stmt =
            conn.prepare("SELECT id, uid, message_id IS NULL FROM messages ORDER BY id")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<(i64, Option<i64>, bool)>>>()?)
    });
    let kept = kept.await.unwrap();
    if thrown_away {
        assert_eq!(kept.len(), 1, "{kept:?}");
    } else {
        assert_eq!(kept.len(), 2, "{kept:?}");
        assert_eq!(kept[0], (written, None, true));
    }
    assert_eq!(kept.last().unwrap().1, Some(44));
    assert_eq!(
        crate::sync::is_local_only_draft(&ctx, written)
            .await
            .unwrap(),
        !thrown_away
    );
    imap::logout(session).await;
    server.await.unwrap();
}

/// New mail the server won't search for isn't passed over: the UIDs past
/// the last one seen wait for a search that answers. Taking the refusal for
/// "nothing new" skipped them for good (#939). Only more UIDs than are asked
/// for as they are take a search.
#[tokio::test]
async fn a_refused_search_for_new_mail_skips_none() {
    let next = 43 + UNSEARCHED_MOST + 1;
    let refusal = "NO [SERVERBUG] Internal error occurred";
    let (port, server) = server_answering_search(refusal, "", next).await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    store_headers(
        &ctx,
        &config,
        &folder,
        vec![deletion_header(41, false), deletion_header(42, false)],
        None,
        NewHeaders::Insert,
    )
    .await
    .unwrap();
    let folder_id = folder.id;
    let folder = ctx
        .db
        .write(move |conn| {
            repo::folders::set_last_seen_uid(conn, folder_id, 42)?;
            Ok(repo::folders::get(conn, folder_id)?.unwrap())
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);

    let synced = sync_folder(
        &ctx,
        &config,
        &mut session,
        &folder,
        FolderCheck {
            flags: false,
            removals: false,
            reported: None,
            known: None,
            highest: None,
            whole: false,
        },
        &hist_tx,
        &mut None,
    )
    .await;
    let last_seen = ctx
        .db
        .read(move |conn| Ok(repo::folders::get(conn, folder_id)?.unwrap().last_seen_uid))
        .await
        .unwrap();
    assert_eq!(last_seen, 42, "UIDs no search returned must stay unseen");
    assert!(
        matches!(synced, Err(CoreError::ImapRefused(_))),
        "{synced:?}"
    );
    imap::logout(session).await;
    server.await.unwrap();
}

/// A FETCH reply with UID `uid`'s header, as a header fetch asks for it.
fn header_reply(number: u32, uid: u32) -> String {
    let header = format!(
        "Message-ID: <cut-{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: reader@example.test\r\nSubject: Message {uid}\r\n\r\n"
    );
    format!(
        "* {number} FETCH (UID {uid} FLAGS () INTERNALDATE \"15-Dec-2026 10:00:00 +0000\" RFC822.SIZE 200 BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] {{{}}}\r\n{header})\r\n",
        header.len()
    )
}

/// A server whose INBOX holds the UIDs `search` lists, up to 45, and that
/// answers a FETCH as `fetch` says for its UID set and tag.
async fn cutting_short_server(
    search: &'static str,
    mut fetch: impl FnMut(&str, &str) -> String + Send + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    cutting_short_server_with(search, move |_, set, tag| fetch(set, tag)).await
}

/// [`cutting_short_server`], whose `fetch` gets the whole command too.
async fn cutting_short_server_with(
    search: &'static str,
    mut fetch: impl FnMut(&str, &str, &str) -> String + Send + 'static,
) -> (u16, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match (fields[1], fields.get(2).copied()) {
            ("LOGIN", _) => format!("{tag} OK logged in\r\n"),
            ("CAPABILITY", _) => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
            ("SELECT", _) => format!(
                "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT 46] next\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            ("UID", Some("SEARCH")) => format!("* SEARCH {search}\r\n{tag} OK search\r\n"),
            ("UID", Some("FETCH")) => fetch(command, fields[3], tag),
            _ => panic!("unexpected command {command:?}"),
        }
    });
    (port, commands, server)
}

/// The folder, with every UID up to `uid` seen.
async fn seen_through(ctx: &SyncCtx, folder_id: i64, uid: i64) -> Folder {
    ctx.db
        .write(move |conn| {
            repo::folders::set_last_seen_uid(conn, folder_id, uid)?;
            Ok(repo::folders::get(conn, folder_id)?.unwrap())
        })
        .await
        .unwrap()
}

/// The last UID the folder's new mail scan went through.
async fn last_seen(ctx: &SyncCtx, folder_id: i64) -> i64 {
    ctx.db
        .read(move |conn| Ok(repo::folders::get(conn, folder_id)?.unwrap().last_seen_uid))
        .await
        .unwrap()
}

/// The UIDs of the folder's stored messages, in order.
pub(super) async fn stored_uids(ctx: &SyncCtx, folder_id: i64) -> Vec<i64> {
    let mut uids: Vec<i64> = ctx
        .db
        .read(move |conn| repo::messages::uids_in_folder(conn, folder_id))
        .await
        .unwrap()
        .into_iter()
        .map(|(_, uid)| uid)
        .collect();
    uids.sort_unstable();
    uids
}

/// The folder's header failures, by UID.
async fn header_failures(ctx: &SyncCtx, account_id: i64) -> Vec<repo::sync_failures::SyncFailure> {
    let mut failures = ctx
        .db
        .read(move |conn| repo::sync_failures::due_headers(conn, account_id, i64::MAX, 100))
        .await
        .unwrap();
    failures.sort_by_key(|failure| failure.uid);
    failures
}

/// The messages that queued a new mail notification, in order.
async fn notified_messages(ctx: &SyncCtx) -> Vec<i64> {
    ctx.db
        .read(|conn| {
            Ok(conn
                .prepare("SELECT message_id FROM notification_outbox ORDER BY message_id")?
                .query_map([], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
        .unwrap()
}

const NO_CHECK: FolderCheck = FolderCheck {
    flags: false,
    removals: false,
    reported: None,
    known: None,
    highest: None,
    whole: false,
};

/// A header FETCH the server turns down after sending some of the messages
/// passes over none of them: those it sent are stored, the rest wait in the
/// failure ledger, and the folder's cursor moves on, so one message the
/// server can't read holds up neither the rest nor the new mail after it.
/// Taking the NO for "no more messages" skipped them for good (#968).
#[tokio::test]
async fn a_header_fetch_the_server_turns_down_skips_no_mail() {
    let (port, _commands, server) = cutting_short_server("43 44 45", |set, tag| match set {
        "43:45" => format!(
            "{}{}{tag} NO [SERVERBUG] Internal error occurred\r\n",
            header_reply(1, 43),
            header_reply(3, 45)
        ),
        "44" => format!("{}{tag} OK fetched\r\n", header_reply(2, 44)),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let folder = seen_through(&ctx, folder.id, 42).await;
    let mut session = connect(&ctx, &config).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);

    let synced = sync_folder(
        &ctx,
        &config,
        &mut session,
        &folder,
        NO_CHECK,
        &hist_tx,
        &mut None,
    )
    .await;
    assert!(matches!(synced, Ok(false)), "{synced:?}");
    assert_eq!(stored_uids(&ctx, folder.id).await, [43, 45]);
    assert_eq!(last_seen(&ctx, folder.id).await, 45);
    let failures = header_failures(&ctx, config.id).await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].uid, Some(44));
    assert_eq!(
        failures[0].last_error,
        "NO [SERVERBUG] Internal error occurred"
    );
    assert!(failures[0].next_retry_at.is_some_and(|at| at > now_ms()));
    // The scan's first live UID goes with it: everything up to UIDNEXT came
    // before the account was followed.
    assert_eq!(failures[0].notify_min_uid, Some(46));

    // Once due, the ledger fetches it by itself.
    ctx.db
        .write(|conn| Ok(conn.execute("UPDATE sync_failures SET next_retry_at = 0", [])?))
        .await
        .unwrap();
    let mut session = Some(session);
    assert!(
        retry_one_header_failure(&ctx, &config, &mut session)
            .await
            .unwrap()
    );
    assert_eq!(stored_uids(&ctx, folder.id).await, [43, 44, 45]);
    assert!(header_failures(&ctx, config.id).await.is_empty());
    // As launch catch-up, it stays as quiet as the two the scan stored.
    assert!(notified_messages(&ctx).await.is_empty());
    imap::logout(session.unwrap()).await;
    server.await.unwrap();
}

/// Dovecot closes the session over a message it can't read rather than
/// answer NO. The headers it sent before stay, and the messages it left out
/// wait in the ledger as for a NO, so a message that does this every time
/// doesn't hold the folder's new mail back (#968).
#[tokio::test]
async fn a_header_fetch_the_server_closes_skips_no_mail() {
    let (port, _commands, server) = cutting_short_server("43 44 45", |set, _| match set {
        "43:45" => format!(
            "{}* BYE FETCH failed: Internal error occurred\r\n",
            header_reply(1, 43)
        ),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let folder = seen_through(&ctx, folder.id, 42).await;
    let mut session = connect(&ctx, &config).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);

    let synced = sync_folder(
        &ctx,
        &config,
        &mut session,
        &folder,
        NO_CHECK,
        &hist_tx,
        &mut None,
    )
    .await;
    assert!(
        matches!(&synced, Err(CoreError::Imap(error)) if error.contains("FETCH failed")),
        "{synced:?}"
    );
    assert_eq!(stored_uids(&ctx, folder.id).await, [43]);
    assert_eq!(last_seen(&ctx, folder.id).await, 45);
    let failures = header_failures(&ctx, config.id).await;
    assert_eq!(
        failures
            .iter()
            .map(|failure| failure.uid)
            .collect::<Vec<_>>(),
        [Some(44), Some(45)]
    );
    imap::logout(session).await;
    server.await.unwrap();
}

/// The ledger lets go of a message the server completes a FETCH without, as
/// it was expunged, and puts one whose FETCH closes the session back in line
/// instead of first again, where it held up everything after it (#968).
#[tokio::test]
async fn the_header_ledger_lets_go_of_gone_mail_and_requeues_what_fails() {
    let (port, _commands, server) = cutting_short_server("", |set, tag| match set {
        "44" => format!("{tag} OK fetched\r\n"),
        "45" => "* BYE FETCH failed: Internal error occurred\r\n".to_owned(),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let folder_id = folder.id;
    ctx.db
        .write(move |conn| {
            repo::sync_failures::record_header_at(conn, folder_id, 44, Some(0), "parse", None, 1)?;
            repo::sync_failures::record_header_at(conn, folder_id, 45, Some(0), "parse", None, 2)
        })
        .await
        .unwrap();
    let mut session = Some(connect(&ctx, &config).await.unwrap());

    assert!(
        retry_one_header_failure(&ctx, &config, &mut session)
            .await
            .unwrap()
    );
    let failures = header_failures(&ctx, config.id).await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].uid, Some(45));

    let retried = retry_one_header_failure(&ctx, &config, &mut session).await;
    assert!(
        matches!(&retried, Err(CoreError::Imap(error)) if error.contains("FETCH failed")),
        "{retried:?}"
    );
    let failures = header_failures(&ctx, config.id).await;
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0].attempts, 2);
    assert!(failures[0].next_retry_at.is_some_and(|at| at > now_ms()));
    assert!(
        !retry_one_header_failure(&ctx, &config, &mut session)
            .await
            .unwrap(),
        "nothing is due until then"
    );
    imap::logout(session.unwrap()).await;
    server.await.unwrap();
}

/// A FETCH reply with UID `uid`'s header and the `extra` header lines, for
/// mail that arrived just now.
fn arriving_header_reply(number: u32, uid: u32, extra: &str) -> String {
    let header = format!(
        "Message-ID: <arriving-{uid}@example.test>\r\nFrom: sender@example.test\r\nTo: reader@example.test\r\nSubject: Message {uid}\r\n{extra}\r\n"
    );
    let arrived = chrono::Utc::now().format("%d-%b-%Y %H:%M:%S +0000");
    format!(
        "* {number} FETCH (UID {uid} FLAGS () INTERNALDATE \"{arrived}\" RFC822.SIZE 200 BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT)] {{{}}}\r\n{header})\r\n",
        header.len()
    )
}

/// New Inbox mail a cut-short FETCH left to the ledger goes through the
/// rules and notifies once the ledger fetches it, as it would have from the
/// scan. The ledger asks for the headers the rules test too. It stored such
/// mail unsorted and without a word (#995).
#[tokio::test]
async fn new_inbox_mail_the_ledger_fetches_again_is_sorted_and_notifies() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let (port, commands, server) = cutting_short_server_with("43 44 45", |command, set, tag| {
        // A server sends only the header fields a FETCH asks for.
        let spam = if command.contains("X-SPAM-FLAG") {
            "X-Spam-Flag: YES\r\n"
        } else {
            ""
        };
        match set {
            "43:45" => format!(
                "{}{tag} NO [SERVERBUG] Internal error occurred\r\n",
                arriving_header_reply(1, 43, "")
            ),
            "44" => format!("{}{tag} OK fetched\r\n", arriving_header_reply(2, 44, "")),
            "45" => format!("{}{tag} OK fetched\r\n", arriving_header_reply(3, 45, spam)),
            other => panic!("unexpected UID set {other}"),
        }
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let (account_id, inbox) = (config.id, folder.id);
    let spam = ctx
        .db
        .write(move |conn| {
            let spam = repo::folders::upsert(conn, account_id, "Spam", Some("/"), None)?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(account_id),
                    name: "Spam".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::Header,
                        header: "X-Spam-Flag".into(),
                        op: RuleOp::Is,
                        value: "YES".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: spam }],
                    stop: false,
                },
                0,
            )?;
            Ok(spam)
        })
        .await
        .unwrap();
    let folder = seen_through(&ctx, inbox, 42).await;
    let mut session = connect(&ctx, &config).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    // The account was followed from before UID 43 arrived.
    let mut baseline = Some(InboxBaseline {
        uid_validity: Some(7),
        first_live_uid: 43,
        removals_due: false,
        messages: None,
    });

    let synced = sync_folder(
        &ctx,
        &config,
        &mut session,
        &folder,
        NO_CHECK,
        &hist_tx,
        &mut baseline,
    )
    .await;
    assert!(matches!(synced, Ok(false)), "{synced:?}");
    let failures = header_failures(&ctx, account_id).await;
    assert_eq!(
        failures
            .iter()
            .map(|failure| (failure.uid, failure.notify_min_uid))
            .collect::<Vec<_>>(),
        [(Some(44), Some(43)), (Some(45), Some(43))]
    );

    ctx.db
        .write(|conn| Ok(conn.execute("UPDATE sync_failures SET next_retry_at = 0", [])?))
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let mut session = Some(session);
    for _ in 0..2 {
        assert!(
            retry_one_header_failure(&ctx, &config, &mut session)
                .await
                .unwrap()
        );
    }
    assert!(header_failures(&ctx, account_id).await.is_empty());
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| command.contains("UID FETCH 45 ") && command.contains("X-SPAM-FLAG")),
        "{:?}",
        commands.lock().unwrap()
    );

    // The spam the rule filed away stays silent; the other notifies, like
    // the message the scan stored.
    let (first, kept, filed) = ctx
        .db
        .read(move |conn| {
            let row = |uid| repo::messages::by_folder_uid(conn, inbox, uid);
            let filed = conn.query_row(
                "SELECT id FROM messages WHERE message_id = 'arriving-45@example.test'",
                [],
                |row| row.get::<_, i64>(0),
            )?;
            Ok((row(43)?.unwrap(), row(44)?.unwrap(), filed))
        })
        .await
        .unwrap();
    let (filed_folder, filed_action) = ctx
        .db
        .read(move |conn| {
            let folder = conn.query_row(
                "SELECT folder_id FROM messages WHERE id = ?1",
                [filed],
                |row| row.get::<_, Option<i64>>(0),
            )?;
            let action = conn.query_row(
                "SELECT kind FROM pending_actions WHERE message_id = ?1",
                [filed],
                |row| row.get::<_, String>(0),
            )?;
            Ok((folder, action))
        })
        .await
        .unwrap();
    assert_eq!((filed_folder, filed_action.as_str()), (Some(spam), "move"));
    assert_eq!(notified_messages(&ctx).await, [first.id, kept.id]);
    let new_mail: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            CoreEvent::MailNew { thread_ids, .. } => Some(thread_ids),
            _ => None,
        })
        .collect();
    assert_eq!(new_mail, [kept.thread_id.into_iter().collect::<Vec<_>>()]);
    imap::logout(session.unwrap()).await;
    server.await.unwrap();
}

/// A check of the account fetches the new mail its Inbox scan left to the
/// ledger, once it is due, on the connection new mail comes on. Only the
/// history worker fetched it, which waits for the account's turn at older
/// mail and, as here, for an unmetered network (#1080).
#[tokio::test]
async fn new_inbox_mail_in_the_ledger_comes_with_the_next_check() {
    let (port, commands, server) = cutting_short_server("43 44 45", |set, tag| match set {
        "43:45" => format!(
            "{}{}{tag} NO [SERVERBUG] Internal error occurred\r\n",
            arriving_header_reply(1, 43, ""),
            arriving_header_reply(3, 45, "")
        ),
        "44" => format!("{}{tag} OK fetched\r\n", arriving_header_reply(2, 44, "")),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    ctx.metered.set_probe(Arc::new(|| true));
    ctx.metered.set_pause(true);
    assert!(ctx.metered.downloads_wait());
    let inbox = seen_through(&ctx, folder.id, 42).await.id;
    let mut session = connect(&ctx, &config).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    // The account was followed from before UID 43 arrived.
    let mut baseline = Some(InboxBaseline {
        uid_validity: Some(7),
        first_live_uid: 43,
        removals_due: false,
        messages: None,
    });
    let mode = |cycle| CycleMode {
        started: now_ms(),
        cycle,
        foreground_only: false,
        immediate_follow_up: false,
        list_status: false,
        inbox_pushed: PushedChanges::default(),
        folders: FolderSync::default(),
    };

    let remaining = run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut baseline,
        &mut listed_now(),
        mode(1),
    )
    .await
    .unwrap();
    assert!(!remaining);
    assert_eq!(stored_uids(&ctx, inbox).await, [43, 45]);
    // It waits its minute, as the ledger had it wait before.
    assert!(
        !commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| command.contains("UID FETCH 44 ")),
        "{:?}",
        commands.lock().unwrap()
    );

    ctx.db
        .write(|conn| Ok(conn.execute("UPDATE sync_failures SET next_retry_at = 0", [])?))
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let remaining = run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut baseline,
        &mut listed_now(),
        mode(2),
    )
    .await
    .unwrap();
    assert!(!remaining);
    assert_eq!(stored_uids(&ctx, inbox).await, [43, 44, 45]);
    assert!(header_failures(&ctx, config.id).await.is_empty());
    // It notifies, as it would have from the scan.
    let arrived = ctx
        .db
        .read(move |conn| Ok(repo::messages::by_folder_uid(conn, inbox, 44)?.unwrap()))
        .await
        .unwrap();
    assert!(notified_messages(&ctx).await.contains(&arrived.id));
    let new_mail: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            CoreEvent::MailNew { thread_ids, .. } => Some(thread_ids),
            _ => None,
        })
        .collect();
    assert_eq!(
        new_mail,
        [arrived.thread_id.into_iter().collect::<Vec<_>>()]
    );
    imap::logout(session).await;
    server.await.unwrap();
}

/// The UIDs a UID set such as `44:45` or `44,46` names.
fn uids_in(set: &str) -> Vec<u32> {
    set.split(',')
        .flat_map(|range| match range.split_once(':') {
            Some((first, last)) => first.parse().unwrap()..=last.parse().unwrap(),
            None => {
                let uid = range.parse().unwrap();
                uid..=uid
            }
        })
        .collect()
}

/// Which of the ledger's fetches takes new Inbox mail again.
#[derive(Clone, Copy)]
enum Retry {
    /// A check, on the connection new mail comes on (#1080).
    Live,
    /// The history worker.
    History,
}

/// New Inbox mail the ledger fetches again, held by a rule on the body,
/// gets its body on the same connection straight after, as from the scan,
/// so the rule sorts it now rather than without the body 5 minutes later.
async fn a_rule_on_the_body_holds_mail_the_ledger_fetches_again(retry: Retry) {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let text = |uid| {
        if uid == 44 {
            "Unsubscribe here"
        } else {
            "Hello"
        }
    };
    let (port, commands, server) = cutting_short_server_with("", move |command, set, tag| {
        let mut reply = String::new();
        for uid in uids_in(set) {
            reply.push_str(&if command.contains("BODYSTRUCTURE") {
                format!(
                    "* {uid} FETCH (UID {uid} BODYSTRUCTURE (\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" {} 1))\r\n",
                    text(uid).len()
                )
            } else if command.contains("BODY.PEEK[TEXT]") {
                // A message of one part comes whole, with its content headers.
                let header = "Content-Type: text/plain; charset=utf-8\r\n\r\n";
                format!(
                    "* {uid} FETCH (UID {uid} BODY[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] {{{}}}\r\n{header} BODY[TEXT] {{{}}}\r\n{})\r\n",
                    header.len(),
                    text(uid).len(),
                    text(uid)
                )
            } else {
                assert!(command.contains("HEADER.FIELDS (MESSAGE-ID"), "{command:?}");
                arriving_header_reply(uid, uid, "")
            });
        }
        format!("{reply}{tag} OK fetched\r\n")
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let (account_id, inbox) = (config.id, folder.id);
    let news = ctx
        .db
        .write(move |conn| {
            let news = repo::folders::upsert(conn, account_id, "News", Some("/"), None)?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(account_id),
                    name: "Lists".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::Body,
                        header: String::new(),
                        op: RuleOp::Contains,
                        value: "unsubscribe".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: news }],
                    stop: false,
                },
                0,
            )?;
            // The scan synced the Inbox and left both, which arrived while
            // the account was followed.
            repo::folders::set_uid_state(conn, inbox, Some(7), Some(46))?;
            for uid in [44, 45] {
                repo::sync_failures::record_header(conn, inbox, uid, Some(0), "NO", Some(43))?;
            }
            Ok(news)
        })
        .await
        .unwrap();
    let folder = seen_through(&ctx, inbox, 45).await;
    let mut session = connect(&ctx, &config).await.unwrap();

    match retry {
        Retry::Live => {
            assert!(
                !retry_new_mail(&ctx, &config, &mut session, &folder)
                    .await
                    .unwrap()
            );
        }
        Retry::History => {
            let mut retried = Some(session);
            for _ in 0..2 {
                assert!(
                    retry_one_header_failure(&ctx, &config, &mut retried)
                        .await
                        .unwrap()
                );
            }
            session = retried.unwrap();
        }
    }
    assert!(header_failures(&ctx, account_id).await.is_empty());
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| command.contains("BODY.PEEK[TEXT]")),
        "{:?}",
        commands.lock().unwrap()
    );
    // The one that asks to unsubscribe moved without a word; the other
    // notifies.
    let (moved, kept) = ctx
        .db
        .read(move |conn| {
            let id = |uid: i64| -> rusqlite::Result<i64> {
                conn.query_row(
                    "SELECT id FROM messages WHERE message_id = ?1",
                    [format!("arriving-{uid}@example.test")],
                    |row| row.get(0),
                )
            };
            let (moved, kept) = (id(44)?, id(45)?);
            let folder_of = |id| -> rusqlite::Result<Option<i64>> {
                conn.query_row(
                    "SELECT folder_id FROM messages WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
            };
            assert_eq!(folder_of(moved)?, Some(news));
            assert_eq!(folder_of(kept)?, Some(inbox));
            assert!(repo::messages::rules_waiting_in(conn, inbox)?.is_empty());
            Ok((moved, kept))
        })
        .await
        .unwrap();
    let notified = notified_messages(&ctx).await;
    assert_eq!(notified, [kept], "{moved} moved without a word");
    imap::logout(session).await;
    server.await.unwrap();
}

#[tokio::test]
async fn a_rule_on_the_body_holds_mail_a_check_fetches_again_until_its_body_comes() {
    a_rule_on_the_body_holds_mail_the_ledger_fetches_again(Retry::Live).await;
}

#[tokio::test]
async fn a_rule_on_the_body_holds_mail_the_history_worker_fetches_again_until_its_body_comes() {
    a_rule_on_the_body_holds_mail_the_ledger_fetches_again(Retry::History).await;
}

/// A check fetches 20 of the ledger's new mail again, each alone, and says
/// more is due so the rest comes straight after. One the server turns down
/// waits its 5 minutes while the rest come. Mail that failed 3 times, older
/// mail, and mail that isn't due yet are the history worker's (#1080).
#[tokio::test]
async fn a_check_fetches_the_ledgers_new_mail_twenty_at_a_time() {
    let (port, commands, server) = cutting_short_server("", |set, tag| match set {
        "101" => format!("{tag} NO [SERVERBUG] Internal error occurred\r\n"),
        set => {
            let uid: u32 = set.parse().unwrap();
            assert!((102..=121).contains(&uid), "UID {uid} isn't the check's");
            format!("{}{tag} OK fetched\r\n", arriving_header_reply(1, uid, ""))
        }
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let inbox = folder.id;
    ctx.db
        .write(move |conn| {
            for uid in 101..=121 {
                repo::sync_failures::record_header_at(
                    conn,
                    inbox,
                    uid,
                    Some(0),
                    "NO",
                    Some(100),
                    uid,
                )?;
            }
            // It failed 3 times already.
            for now in [1, 2, 3] {
                repo::sync_failures::record_header_at(
                    conn,
                    inbox,
                    90,
                    Some(0),
                    "NO",
                    Some(80),
                    now,
                )?;
            }
            // Older mail, and mail not due for a while.
            repo::sync_failures::record_header_at(conn, inbox, 30, Some(0), "NO", None, 1)?;
            repo::sync_failures::record_header_at(
                conn,
                inbox,
                122,
                Some(i64::MAX),
                "NO",
                Some(100),
                1,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let folder = seen_through(&ctx, inbox, 122).await;
    let mut session = connect(&ctx, &config).await.unwrap();

    assert!(
        retry_new_mail(&ctx, &config, &mut session, &folder)
            .await
            .unwrap(),
        "one is left for the follow-up"
    );
    assert_eq!(
        stored_uids(&ctx, inbox).await,
        (102..=120).collect::<Vec<i64>>()
    );
    assert!(
        !retry_new_mail(&ctx, &config, &mut session, &folder)
            .await
            .unwrap()
    );
    assert_eq!(
        stored_uids(&ctx, inbox).await,
        (102..=121).collect::<Vec<i64>>()
    );
    let fetched = commands.lock().unwrap().len();
    assert!(
        !retry_new_mail(&ctx, &config, &mut session, &folder)
            .await
            .unwrap()
    );
    assert_eq!(commands.lock().unwrap().len(), fetched, "nothing is due");

    let failures = header_failures(&ctx, config.id).await;
    assert_eq!(
        failures
            .iter()
            .map(|failure| (failure.uid, failure.attempts))
            .collect::<Vec<_>>(),
        [(Some(30), 1), (Some(90), 3), (Some(101), 2), (Some(122), 1)]
    );
    let refused = &failures[2];
    assert!(refused.next_retry_at.is_some_and(|at| at > now_ms()));
    assert_eq!(refused.notify_min_uid, Some(100));
    imap::logout(session).await;
    server.await.unwrap();
}

/// The ledger takes only the message it asked for from a FETCH. Another's
/// change the server sends along is neither stored nor kept to fetch again,
/// and a FETCH with only that in it means the message is gone (#1080).
#[tokio::test]
async fn the_ledger_takes_only_the_message_it_asked_for() {
    let stray = "* 7 FETCH (UID 99 FLAGS (\\Seen))\r\n";
    let (port, _commands, server) = cutting_short_server("", move |set, tag| match set {
        "44" => format!(
            "{stray}{}{tag} OK fetched\r\n",
            arriving_header_reply(2, 44, "")
        ),
        "45" => format!("{stray}{tag} OK fetched\r\n"),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let inbox = folder.id;
    ctx.db
        .write(move |conn| {
            for uid in [44, 45] {
                repo::sync_failures::record_header(conn, inbox, uid, Some(0), "NO", Some(43))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let folder = seen_through(&ctx, inbox, 45).await;
    let mut session = connect(&ctx, &config).await.unwrap();

    assert!(
        !retry_new_mail(&ctx, &config, &mut session, &folder)
            .await
            .unwrap()
    );
    assert_eq!(stored_uids(&ctx, inbox).await, [44]);
    assert!(header_failures(&ctx, config.id).await.is_empty());
    imap::logout(session).await;
    server.await.unwrap();
}

/// A header from the Inbox's scan that fails to parse waits in the ledger
/// with the scan's first live UID, and one from older mail without, so the
/// retry sorts and notifies only new mail (#995).
#[tokio::test]
async fn a_header_that_fails_to_parse_keeps_the_scans_notify_point() {
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let unreadable = |uid| FetchedHeader {
        header_bytes: Vec::new(),
        ..deletion_header(uid, false)
    };
    for (uid, notify_min_uid) in [(50, Some(43)), (30, None)] {
        store_headers(
            &ctx,
            &config,
            &folder,
            vec![unreadable(uid)],
            notify_min_uid,
            NewHeaders::Insert,
        )
        .await
        .unwrap();
    }
    let failures = header_failures(&ctx, config.id).await;
    assert_eq!(
        failures
            .iter()
            .map(|failure| (failure.uid, failure.notify_min_uid))
            .collect::<Vec<_>>(),
        [(Some(30), None), (Some(50), Some(43))]
    );
}

/// Older mail is fetched by the UIDs a search lists in each range, so a
/// FETCH the server cuts short leaves the ledger exactly the messages it
/// left out, rather than every number of the range, and history goes on
/// below them (#968).
#[tokio::test]
async fn history_goes_on_past_a_header_fetch_the_server_turns_down() {
    let (port, commands, server) = cutting_short_server("7 9 11", |set, tag| match set {
        "7,9,11" => format!(
            "{}{tag} NO [SERVERBUG] Internal error occurred\r\n",
            header_reply(1, 7)
        ),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let folder_id = folder.id;
    let folder = ctx
        .db
        .write(move |conn| {
            repo::folders::set_backfill(conn, folder_id, Some(501), false)?;
            Ok(repo::folders::get(conn, folder_id)?.unwrap())
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    imap::select(&mut session, "INBOX").await.unwrap();

    extend_history(&ctx, &config, &mut session, &folder)
        .await
        .unwrap();
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| command.contains("UID SEARCH UID 1:500 UNDELETED")),
        "{:?}",
        commands.lock().unwrap()
    );
    assert_eq!(stored_uids(&ctx, folder_id).await, [7]);
    let failures = header_failures(&ctx, config.id).await;
    // Older mail neither notifies nor goes through the rules when the ledger
    // fetches it again (#995).
    assert_eq!(
        failures
            .iter()
            .map(|failure| (failure.uid, failure.notify_min_uid))
            .collect::<Vec<_>>(),
        [(Some(9), None), (Some(11), None)]
    );
    let folder = ctx
        .db
        .read(move |conn| Ok(repo::folders::get(conn, folder_id)?.unwrap()))
        .await
        .unwrap();
    assert_eq!(folder.backfill_cursor, Some(1));
    assert!(folder.backfill_done);
    imap::logout(session).await;
    server.await.unwrap();
}

async fn store_history(ctx: &SyncCtx, account_id: i64, history: MailHistory) {
    ctx.db
        .write(move |conn| {
            let mut settings = repo::accounts::get_config(conn, account_id)?
                .unwrap()
                .settings;
            settings.mail_history = history;
            repo::accounts::set_settings(conn, account_id, &settings)
        })
        .await
        .unwrap();
}

/// A bounded history download leaves the messages the ledger retries to it,
/// rather than asking for them in every chunk, which kept a chunk the
/// server wouldn't send from ever finishing (#968).
#[tokio::test]
async fn bounded_history_leaves_ledger_messages_to_the_ledger() {
    let (port, commands, server) = cutting_short_server("7 9 11", |set, tag| match set {
        "7,11" => format!(
            "{}{}{tag} OK fetched\r\n",
            header_reply(1, 7),
            header_reply(3, 11)
        ),
        other => panic!("unexpected UID set {other}"),
    })
    .await;
    let (_dir, ctx, config, folder) = deleted_mail_context(port).await;
    let folder_id = folder.id;
    let folder = ctx
        .db
        .write(move |conn| {
            repo::folders::set_backfill(conn, folder_id, None, false)?;
            repo::sync_failures::record_header(conn, folder_id, 9, None, "parse", None)?;
            Ok(repo::folders::get(conn, folder_id)?.unwrap())
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    imap::select(&mut session, "INBOX").await.unwrap();

    // The account got a longer history while this step ran for the earlier
    // one, so the folder isn't complete.
    let history_done = async || {
        ctx.db
            .read(move |conn| Ok(repo::folders::get(conn, folder_id)?.unwrap().backfill_done))
            .await
            .unwrap()
    };
    store_history(&ctx, config.id, MailHistory::All).await;
    bounded_history_backfill(&ctx, &config, &mut session, &folder, MailHistory::OneMonth)
        .await
        .unwrap();
    assert!(!history_done().await);

    store_history(&ctx, config.id, MailHistory::OneMonth).await;
    bounded_history_backfill(&ctx, &config, &mut session, &folder, MailHistory::OneMonth)
        .await
        .unwrap();
    assert_eq!(stored_uids(&ctx, folder_id).await, [7, 11]);
    let fetched: Vec<String> = commands
        .lock()
        .unwrap()
        .iter()
        .filter(|command| command.split_whitespace().nth(2) == Some("FETCH"))
        .filter_map(|command| command.split_whitespace().nth(3).map(str::to_owned))
        .collect();
    assert_eq!(fetched, ["7,11"]);
    let folder = ctx
        .db
        .read(move |conn| Ok(repo::folders::get(conn, folder_id)?.unwrap()))
        .await
        .unwrap();
    assert!(folder.backfill_done);
    imap::logout(session).await;
    server.await.unwrap();
}

/// A message of the account that waits to be matched with its copy on the
/// server, as a server change or a recreated mailbox leaves it.
fn seed_waiting(
    conn: &rusqlite::Connection,
    folder_id: i64,
    message_id: &str,
    received: i64,
) -> i64 {
    conn.execute(
        "INSERT INTO threads (account_id, subject_norm) VALUES (1, ?1)",
        [message_id],
    )
    .unwrap();
    let thread_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO messages (account_id, thread_id, folder_id, message_id, subject, date,
                               internal_date, relink_pending)
         VALUES (1, ?1, ?2, ?3, ?3, ?4, ?4, 1)",
        rusqlite::params![thread_id, folder_id, message_id, received],
    )
    .unwrap();
    conn.last_insert_rowid()
}

async fn still_there(ctx: &SyncCtx, id: i64) -> bool {
    ctx.db
        .read(move |conn| Ok(repo::messages::get_row(conn, id)?.is_some()))
        .await
        .unwrap()
}

#[tokio::test]
async fn waiting_mail_stays_until_each_folder_was_searched() {
    // Nothing listens here.
    let (_dir, ctx, config, inbox) = deleted_mail_context(1).await;
    let inbox_id = inbox.id;
    let (archive_id, waiting) = ctx
        .db
        .write(move |conn| {
            let archive =
                repo::folders::upsert(conn, 1, "Archive", Some("/"), Some(roles::ARCHIVE))?;
            repo::folders::set_backfill(conn, archive, Some(1), false)?;
            Ok((
                archive,
                seed_waiting(conn, inbox_id, "old@example.test", 1_000),
            ))
        })
        .await
        .unwrap();
    let mut session = None;

    // Right after a switch from JMAP, the server's folders aren't known yet.
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE folders SET jmap_id = 'inbox' WHERE id = ?1",
                [inbox_id],
            )?;
            repo::folders::set_backfill(conn, archive_id, Some(1), true)
        })
        .await
        .unwrap();
    settle_unlinked_mail(&ctx, &config, &mut session, &Default::default())
        .await
        .unwrap();
    assert!(still_there(&ctx, waiting).await);

    // A folder still without its history.
    ctx.db
        .write(move |conn| {
            conn.execute(
                "UPDATE folders SET jmap_id = NULL WHERE id = ?1",
                [inbox_id],
            )?;
            repo::folders::set_backfill(conn, archive_id, Some(1), false)
        })
        .await
        .unwrap();
    settle_unlinked_mail(&ctx, &config, &mut session, &Default::default())
        .await
        .unwrap();
    assert!(still_there(&ctx, waiting).await);

    // A server that can't be searched removes nothing.
    ctx.db
        .write(move |conn| repo::folders::set_backfill(conn, archive_id, Some(1), true))
        .await
        .unwrap();
    assert!(
        settle_unlinked_mail(&ctx, &config, &mut session, &Default::default())
            .await
            .is_err()
    );
    assert!(still_there(&ctx, waiting).await);
    assert!(session.is_none());
}

#[tokio::test]
async fn waiting_mail_is_matched_with_the_server_or_removed() {
    let day = 24 * 60 * 60 * 1000;
    let matched_at = now_ms() - 730 * day;
    let since = chrono::DateTime::from_timestamp_millis(matched_at - day)
        .unwrap()
        .date_naive()
        .format("%-d-%b-%Y")
        .to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let command_log = commands.clone();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        let mut selected = String::new();
        loop {
            let command = read_line(&mut stream).await;
            command_log.lock().unwrap().push(command.clone());
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
                "SELECT" => {
                    selected = fields[2].trim_matches('"').to_owned();
                    format!("* 2 EXISTS\r\n* OK [UIDVALIDITY 9] valid\r\n{tag} OK selected\r\n")
                }
                "UID" if fields[2] == "SEARCH" => {
                    assert_eq!(fields[3..].join(" "), format!("SINCE {since} UNDELETED"));
                    // Inbox: mail no local message stands for, the copy of
                    // one that lost its UID, and mail that arrived after the
                    // live sync's last scan.
                    let hits = if selected == "INBOX" { "3 5 60" } else { "7" };
                    format!("* SEARCH {hits}\r\n{tag} OK searched\r\n")
                }
                "UID" if fields[2] == "FETCH" => {
                    let found: &[(u32, &str)] = if selected == "INBOX" {
                        assert_eq!(fields[3], "3,5,60");
                        &[
                            (3, "unrelated@example.test"),
                            (5, "recent@example.test"),
                            (60, "fresh@example.test"),
                        ]
                    } else {
                        assert_eq!(fields[3], "7");
                        &[(7, "old@example.test")]
                    };
                    let mut response = String::new();
                    for (index, (uid, message_id)) in found.iter().enumerate() {
                        let header = format!(
                            "Message-ID: <{message_id}>\r\nFrom: sender@example.test\r\nSubject: {message_id}\r\n\r\n"
                        );
                        response.push_str(&format!(
                            "* {} FETCH (UID {uid} FLAGS () BODY[HEADER.FIELDS (MESSAGE-ID FROM SUBJECT)] {{{}}}\r\n{header})\r\n",
                            index + 1,
                            header.len()
                        ));
                    }
                    response.push_str(&format!("{tag} OK fetched\r\n"));
                    response
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let (dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let gone_file = dir.path().join("gone.eml");
    tokio::fs::write(&gone_file, b"Subject: gone\r\n\r\n")
        .await
        .unwrap();
    let gone_path = gone_file.to_str().unwrap().to_owned();
    let inbox_id = inbox.id;
    let (archive_id, matched, recent, gone, busy) = ctx
        .db
        .write(move |conn| {
            repo::folders::set_last_seen_uid(conn, inbox_id, 50)?;
            let archive =
                repo::folders::upsert(conn, 1, "Archive", Some("/"), Some(roles::ARCHIVE))?;
            repo::folders::set_backfill(conn, archive, Some(1), true)?;
            let matched = seed_waiting(conn, inbox_id, "old@example.test", matched_at);
            // Within the history, as mail flagged by the upgrade is.
            let recent = seed_waiting(conn, inbox_id, "recent@example.test", now_ms() - 10 * day);
            let gone = seed_waiting(conn, inbox_id, "gone@example.test", matched_at + day);
            conn.execute(
                "UPDATE messages SET raw_path = ?2 WHERE id = ?1",
                rusqlite::params![gone, gone_path],
            )?;
            // Work queued for it keeps it, and leaves it out of the search.
            let busy = seed_waiting(conn, inbox_id, "busy@example.test", matched_at - 365 * day);
            repo::actions::enqueue(
                conn,
                1,
                "star",
                Some(busy),
                None,
                &serde_json::json!({}),
                Some(now_ms() + 60_000),
            )?;
            Ok((archive, matched, recent, gone, busy))
        })
        .await
        .unwrap();

    let matched_thread = ctx
        .db
        .read(move |conn| Ok(repo::messages::get_row(conn, matched)?.unwrap().thread_id))
        .await
        .unwrap()
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let mut session = None;
    settle_unlinked_mail(&ctx, &config, &mut session, &Default::default())
        .await
        .unwrap();
    if let Some(session) = session.take() {
        imap::logout(session).await;
    }
    server.await.unwrap();
    let CoreEvent::MailUpdated { thread_ids } = events.try_recv().unwrap() else {
        panic!("expected a list refresh for the message that moved to Archive");
    };
    assert_eq!(thread_ids, [matched_thread]);

    ctx.db
        .read(move |conn| {
            let row = repo::messages::get_row(conn, matched)?.unwrap();
            assert_eq!((row.folder_id, row.uid), (Some(archive_id), Some(7)));
            let row = repo::messages::get_row(conn, recent)?.unwrap();
            assert_eq!((row.folder_id, row.uid), (Some(inbox_id), Some(5)));
            assert!(repo::messages::get_row(conn, gone)?.is_none());
            assert!(repo::messages::get_row(conn, busy)?.is_some());
            assert_eq!(repo::messages::oldest_relink_pending(conn, 1)?, None);
            // The rest of the mailbox stays outside the history, and the
            // live sync still fetches what arrived since its last scan.
            for message_id in ["unrelated@example.test", "fresh@example.test"] {
                assert!(repo::messages::by_message_id(conn, 1, message_id)?.is_none());
            }
            assert_eq!(
                repo::folders::get(conn, inbox_id)?.unwrap().last_seen_uid,
                50
            );
            Ok(())
        })
        .await
        .unwrap();
    assert!(!gone_file.exists());
    assert_eq!(
        commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| command.contains(" SELECT "))
            .count(),
        2
    );
}

#[test]
fn reported_changes_are_rechecked_only_where_new_mail_does_not_explain_them() {
    let known = repo::folders::ServerStatus {
        uidvalidity: Some(7),
        uidnext: Some(51),
        messages: Some(50),
        unseen: Some(5),
        highestmodseq: None,
    };
    let now = |messages, uid_next, unseen| imap::MailboxStatus {
        messages,
        uid_next: Some(uid_next),
        unseen: Some(unseen),
        uid_validity: Some(7),
        mod_sequence: None,
    };
    let check = |reported| FolderCheck {
        reported: Some(reported),
        known: Some(known),
        ..Default::default()
    };

    assert!(check(now(50, 51, 5)).unchanged());
    assert!(!check(now(50, 51, 4)).unchanged());
    assert!(!check(now(50, 52, 5)).unchanged());
    // Two new messages, one of them unread, explain the whole change.
    assert_eq!(check(now(52, 53, 6)).reconcile(2, 1, true), (false, false));
    // A message was read elsewhere while an unread one arrived.
    assert_eq!(check(now(51, 52, 5)).reconcile(1, 1, true), (true, false));
    // A message was removed elsewhere.
    assert_eq!(check(now(49, 51, 5)).reconcile(0, 0, true), (false, true));
    // A folder still catching up with new mail is compared once it has.
    assert_eq!(check(now(49, 51, 4)).reconcile(0, 0, false), (false, false));
    // Without counts from the last sync there is nothing to compare yet.
    let first = FolderCheck {
        known: Some(repo::folders::ServerStatus {
            messages: None,
            unseen: None,
            ..known
        }),
        ..check(now(50, 51, 4))
    };
    assert!(!first.unchanged());
    assert_eq!(first.reconcile(0, 0, true), (false, false));
    // What a full pass or a push asks for is checked regardless.
    let asked = FolderCheck {
        flags: true,
        removals: true,
        ..check(now(52, 53, 6))
    };
    assert_eq!(asked.reconcile(2, 1, true), (true, true));
}

/// A folder that reports what it did at its last sync is not opened; one
/// whose unread count fell is opened and its read state checked again.
#[tokio::test]
async fn list_status_opens_only_the_folders_that_changed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let command_log = commands.clone();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        loop {
            let command = read_line(&mut stream).await;
            if command.is_empty() {
                break;
            }
            command_log.lock().unwrap().push(command.clone());
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => {
                    format!("* CAPABILITY IMAP4rev1 IDLE LIST-STATUS\r\n{tag} OK capability\r\n")
                }
                "LIST" => {
                    assert!(command.contains("RETURN (STATUS"), "{command:?}");
                    format!(
                        "* LIST () \"/\" INBOX\r\n\
                         * STATUS INBOX (MESSAGES 3 UIDNEXT 10 UNSEEN 1 UIDVALIDITY 7)\r\n\
                         * LIST () \"/\" Archive\r\n\
                         * STATUS Archive (MESSAGES 20 UIDNEXT 21 UNSEEN 0 UIDVALIDITY 7)\r\n\
                         * LIST () \"/\" Lists\r\n\
                         * STATUS Lists (MESSAGES 50 UIDNEXT 51 UNSEEN 4 UIDVALIDITY 7)\r\n\
                         {tag} OK list completed\r\n"
                    )
                }
                "SELECT" => {
                    assert!(!command.contains("Archive"), "unchanged folder opened");
                    let (exists, uid_next) = if command.contains("Lists") {
                        (50, 51)
                    } else {
                        (3, 10)
                    };
                    format!(
                        "* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                         * OK [UIDNEXT {uid_next}] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                    )
                }
                "UID" if fields[2] == "FETCH" => {
                    assert!(command.contains("FLAGS"), "{command:?}");
                    format!("* 1 FETCH (UID 50 FLAGS (\\Seen))\r\n{tag} OK fetched\r\n")
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command:?}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    let (archive_id, lists_id, message_id) = ctx
        .db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            let archive_id = synced_folder(conn, account_id, "Archive", 21, 20, 0)?;
            let lists_id = synced_folder(conn, account_id, "Lists", 51, 50, 5)?;
            let message_id = seed_unread(conn, account_id, lists_id, 50)?;
            Ok((archive_id, lists_id, message_id))
        })
        .await
        .unwrap();

    let mut session = connect(&ctx, &config).await.unwrap();
    let offered = imap::capabilities(&mut session).await.unwrap();
    assert!(offered.list_status);
    let (hist_tx, mut hist_rx) = mpsc::channel(1);
    let remaining = run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listed_now(),
        CycleMode {
            started: now_ms(),
            cycle: 1,
            foreground_only: false,
            immediate_follow_up: false,
            list_status: offered.list_status,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await
    .unwrap();
    assert!(!remaining);
    imap::logout(session).await;
    server.await.unwrap();

    let commands = commands.lock().unwrap().clone();
    assert!(
        hist_rx.try_recv().is_err(),
        "folders whose older mail is all downloaded do not wake the history worker"
    );
    assert!(
        !commands.iter().any(|command| command.contains(" STATUS ")),
        "LIST-STATUS answered for every folder: {commands:?}"
    );
    assert!(
        !commands.iter().any(|command| command.contains("UNDELETED")),
        "nothing was removed, so nothing is searched for removals: {commands:?}"
    );
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::get_row(conn, message_id)?.unwrap().is_read);
            let statuses = repo::folders::server_statuses(conn, account_id)?;
            assert_eq!(statuses[&lists_id].unseen, Some(4));
            assert_eq!(statuses[&archive_id].messages, Some(20));
            assert_eq!(statuses[&inbox_id].unseen, Some(1));
            Ok(())
        })
        .await
        .unwrap();
}

/// A folder that reports what it did at its last sync, but with older mail
/// still on the server, is not opened. The cycle wakes the history worker,
/// which does not otherwise get a wake-up for that folder.
#[tokio::test]
async fn an_unchanged_folder_with_older_mail_to_download_wakes_the_history_worker() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        loop {
            let command = read_line(&mut stream).await;
            if command.is_empty() {
                break;
            }
            let fields: Vec<_> = command.split_whitespace().collect();
            let tag = fields[0];
            let response = match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => {
                    format!("* CAPABILITY IMAP4rev1 IDLE LIST-STATUS\r\n{tag} OK capability\r\n")
                }
                "LIST" => format!(
                    "* LIST () \"/\" INBOX\r\n\
                     * STATUS INBOX (MESSAGES 3 UIDNEXT 10 UNSEEN 1 UIDVALIDITY 7)\r\n\
                     * LIST () \"/\" Archive\r\n\
                     * STATUS Archive (MESSAGES 20 UIDNEXT 21 UNSEEN 0 UIDVALIDITY 7)\r\n\
                     {tag} OK list completed\r\n"
                ),
                "SELECT" => {
                    assert!(!command.contains("Archive"), "unchanged folder opened");
                    format!(
                        "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                         * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                    )
                }
                "LOGOUT" => {
                    stream
                        .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                        .await
                        .unwrap();
                    break;
                }
                other => panic!("unexpected command {other}: {command:?}"),
            };
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    ctx.db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            repo::folders::set_server_counts(conn, inbox_id, Some(3), Some(1), None)?;
            // The Archive has its new mail, and its older mail is still to
            // download below UID 5.
            let archive_id = synced_folder(conn, account_id, "Archive", 21, 20, 0)?;
            repo::folders::set_backfill(conn, archive_id, Some(5), false)?;
            Ok(())
        })
        .await
        .unwrap();

    let mut session = connect(&ctx, &config).await.unwrap();
    let offered = imap::capabilities(&mut session).await.unwrap();
    let (hist_tx, mut hist_rx) = mpsc::channel(1);
    let remaining = run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listed_now(),
        CycleMode {
            started: now_ms(),
            cycle: 1,
            foreground_only: false,
            immediate_follow_up: false,
            list_status: offered.list_status,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await
    .unwrap();
    assert!(!remaining);
    imap::logout(session).await;
    server.await.unwrap();

    assert!(
        hist_rx.try_recv().is_ok(),
        "the history worker gets a wake-up for the older mail of the Archive"
    );
}

/// A cycle that reads what it starts from itself; whether more is left.
async fn run_cycle(
    ctx: &SyncCtx,
    config: &AccountConfig,
    session: &mut Session,
    hist_tx: &mpsc::Sender<()>,
    inbox_baseline: &mut Option<InboxBaseline>,
    listing: &mut FolderListing,
    mode: CycleMode,
) -> Result<bool> {
    let end = super::run_cycle(
        ctx,
        config,
        session,
        hist_tx,
        inbox_baseline,
        listing,
        mode,
        None,
    );
    Ok(end.await?.more)
}

/// Does `job` in the store while the code under test waits for its server,
/// which runs on the test's only thread.
pub(super) fn meanwhile(
    db: &Db,
    job: impl FnOnce(&mut rusqlite::Connection) -> Result<()> + Send + 'static,
) {
    let write = db.write(job);
    std::thread::scope(|threads| {
        let done = threads.spawn(|| futures::executor::block_on(write));
        done.join().unwrap().unwrap();
    });
}

/// A folder list read just now, so a cycle doesn't read it again.
fn listed_now() -> FolderListing {
    FolderListing {
        listed_at: Some(tokio::time::Instant::now()),
        ..FolderListing::default()
    }
}

/// A folder synced up to `uid_next`, with the counts the server last gave.
fn synced_folder(
    conn: &rusqlite::Connection,
    account_id: i64,
    path: &str,
    uid_next: i64,
    messages: i64,
    unseen: i64,
) -> crate::Result<i64> {
    let id = repo::folders::upsert(conn, account_id, path, Some("/"), None)?;
    repo::folders::set_uid_state(conn, id, Some(7), Some(uid_next))?;
    repo::folders::set_last_seen_uid(conn, id, uid_next - 1)?;
    repo::folders::set_backfill(conn, id, Some(1), true)?;
    repo::folders::set_server_counts(conn, id, Some(messages), Some(unseen), None)?;
    Ok(id)
}

/// Inserts an unread message with `uid` in `folder_id`.
fn seed_unread(
    conn: &rusqlite::Connection,
    account_id: i64,
    folder_id: i64,
    uid: i64,
) -> crate::Result<i64> {
    let thread_id = repo::threads::create(conn, account_id, None, "digest")?;
    let message_id = repo::messages::insert(
        conn,
        &NewMessage {
            account_id,
            folder_id,
            uid: Some(uid),
            message_id: Some(format!("{uid}@example.test")),
            gm_msgid: None,
            gm_thrid: None,
            subject: "Digest".into(),
            from: Some(Address {
                name: None,
                email: "list@example.test".into(),
            }),
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: Vec::new(),
            date: 1,
            internal_date: None,
            is_read: false,
            is_starred: false,
            is_draft: false,
            is_outgoing: false,
            is_automated: true,
            has_attachments: false,
            size: None,
            snippet: String::new(),
            references: Vec::new(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            list_post: None,
            sender_addr: None,
            sender_verification: SenderVerification::None,
            receipt_to: Vec::new(),
            receipt_confirm: false,
            receipt_handled: false,
            importance: Default::default(),
        },
        thread_id,
    )?;
    repo::threads::recompute(conn, thread_id)?;
    Ok(message_id)
}

/// Serves one connection until LOGOUT, logging each command in `commands`
/// and answering it with `respond`, which gets the command and its words.
fn serve(
    listener: tokio::net::TcpListener,
    commands: Arc<Mutex<Vec<String>>>,
    mut respond: impl FnMut(&str, &[&str]) -> String + Send + 'static,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
        stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
        loop {
            let command = read_command(&mut stream).await;
            if command.is_empty() {
                break;
            }
            commands.lock().unwrap().push(command.clone());
            let fields: Vec<_> = command.split_whitespace().collect();
            if fields[1] == "LOGOUT" {
                let tag = fields[0];
                stream
                    .write_all(format!("* BYE closing\r\n{tag} OK logout\r\n").as_bytes())
                    .await
                    .unwrap();
                break;
            }
            let response = respond(&command, &fields);
            stream.write_all(response.as_bytes()).await.unwrap();
        }
    })
}

/// The mailboxes `commands` selected, in order.
fn selected_folders(commands: &[String]) -> Vec<&str> {
    commands
        .iter()
        .filter(|command| command.split_whitespace().nth(1) == Some("SELECT"))
        .filter_map(|command| command.split('"').nth(1))
        .collect()
}

/// Gmail renames its folders when its language changes, and the old names
/// then answer `NO [NONEXISTENT]` (issue #215). That one folder must not
/// stop the cycle: the folders after it still sync on the same connection,
/// and the folder list is read again, so the old folder goes away and the
/// folder under its new name syncs straight away.
#[tokio::test]
async fn a_folder_the_server_no_longer_has_does_not_stop_the_cycle() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut selected = "";
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "STATUS" | "SELECT" if command.contains("\"Gone\"") => {
                selected = "";
                format!(
                    "{tag} NO [NONEXISTENT] Unknown Mailbox: Gone \
                     (now in authenticated state) (Failure)\r\n"
                )
            }
            "STATUS" if command.contains("\"Projects\"") => format!(
                "* STATUS Projects (MESSAGES 50 UIDNEXT 51 UNSEEN 4 UIDVALIDITY 7)\r\n\
                 {tag} OK status\r\n"
            ),
            "STATUS" => format!(
                "* STATUS INBOX (MESSAGES 3 UIDNEXT 10 UNSEEN 0 UIDVALIDITY 7)\r\n\
                 {tag} OK status\r\n"
            ),
            "SELECT" => {
                let (name, exists, uid_next) = if command.contains("\"Projects\"") {
                    ("Projects", 50, 51)
                } else {
                    ("INBOX", 3, 10)
                };
                selected = name;
                format!(
                    "* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                     * OK [UIDNEXT {uid_next}] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                )
            }
            "UID" if fields[2] == "FETCH" && selected == "Projects" => {
                format!("* 1 FETCH (UID 50 FLAGS (\\Seen))\r\n{tag} OK fetched\r\n")
            }
            "UID" if fields[2] == "FETCH" => format!("{tag} OK fetched\r\n"),
            // Gone is listed no more; Renamed is what it became.
            "LIST" => format!(
                "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                 * LIST (\\HasNoChildren) \"/\" Projects\r\n\
                 * LIST (\\HasNoChildren) \"/\" Renamed\r\n\
                 {tag} OK list completed\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    let (gone_id, message_id) = ctx
        .db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            // Synced before Projects: the old name comes first.
            let gone_id = synced_folder(conn, account_id, "Gone", 21, 20, 0)?;
            let projects_id = synced_folder(conn, account_id, "Projects", 51, 50, 5)?;
            let message_id = seed_unread(conn, account_id, projects_id, 50)?;
            Ok((gone_id, message_id))
        })
        .await
        .unwrap();

    let mut session = connect(&ctx, &config).await.unwrap();
    let offered = imap::capabilities(&mut session).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    let follow_up = match run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listed_now(),
        CycleMode {
            started: now_ms(),
            cycle: 1,
            foreground_only: false,
            immediate_follow_up: false,
            list_status: offered.list_status,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await
    {
        Ok(follow_up) => follow_up,
        Err(error) => panic!("the cycle stopped at the missing folder: {error}"),
    };
    assert!(
        follow_up,
        "the folder under its new name waits for a later cycle"
    );
    imap::logout(session).await;
    server.await.unwrap();

    let commands = commands.lock().unwrap().clone();
    assert_eq!(selected_folders(&commands), ["INBOX", "Gone", "Projects"]);
    let refused = commands
        .iter()
        .position(|command| command.contains("SELECT \"Gone\""))
        .unwrap();
    assert!(
        commands[refused..]
            .iter()
            .any(|command| command.contains(" LIST ")),
        "the folder list wasn't read again: {commands:?}"
    );
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::get_row(conn, message_id)?.unwrap().is_read);
            let listed = repo::folders::list(conn, Some(account_id))?
                .into_iter()
                .map(|folder| (folder.id, folder.path))
                .collect::<Vec<_>>();
            assert!(
                listed.iter().all(|(id, _)| *id != gone_id),
                "the folder the server no longer lists is still shown: {listed:?}"
            );
            assert!(
                listed.iter().any(|(_, path)| path == "Renamed"),
                "{listed:?}"
            );
            // Gone, not refused: nothing to show on a folder that went.
            assert_eq!(
                repo::folders::sync_refusals(conn, Some(account_id))?,
                HashMap::new()
            );
            Ok(())
        })
        .await
        .unwrap();
}

/// A folder the server lists but won't open, such as one without read
/// rights, is skipped as well. The folder list then still has it, so the
/// next refusals don't read the list again before it is due.
#[tokio::test]
async fn a_refused_folder_the_server_still_lists_is_not_listed_again() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "STATUS" | "SELECT" if command.contains("\"Locked\"") => {
                format!("{tag} NO [NOPERM] Permission denied\r\n")
            }
            "STATUS" => format!(
                "* STATUS INBOX (MESSAGES 3 UIDNEXT 10 UNSEEN 0 UIDVALIDITY 7)\r\n\
                 {tag} OK status\r\n"
            ),
            "SELECT" => format!(
                "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                 * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            "UID" if fields[2] == "FETCH" => format!("{tag} OK fetched\r\n"),
            "LIST" => format!(
                "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                 * LIST (\\HasNoChildren) \"/\" Locked\r\n\
                 {tag} OK list completed\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    let locked_id = ctx
        .db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            synced_folder(conn, account_id, "Locked", 21, 20, 0)
        })
        .await
        .unwrap();

    let mut session = connect(&ctx, &config).await.unwrap();
    let offered = imap::capabilities(&mut session).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    // Never listed yet: the first cycle reads the folder list first thing.
    let mut listing = FolderListing::default();
    for cycle in 1..=2 {
        let result = run_cycle(
            &ctx,
            &config,
            &mut session,
            &hist_tx,
            &mut None,
            &mut listing,
            CycleMode {
                started: now_ms(),
                cycle,
                foreground_only: false,
                immediate_follow_up: false,
                list_status: offered.list_status,
                inbox_pushed: PushedChanges::default(),
                folders: FolderSync::default(),
            },
        )
        .await;
        assert!(matches!(result, Ok(false)), "cycle {cycle}: {result:?}");
    }
    imap::logout(session).await;
    server.await.unwrap();

    let commands = commands.lock().unwrap().clone();
    assert_eq!(
        selected_folders(&commands),
        ["INBOX", "Locked", "INBOX", "Locked"]
    );
    let lists = commands
        .iter()
        .filter(|command| command.contains(" LIST "))
        .count();
    assert_eq!(lists, 1, "{commands:?}");
    let (locked_listed, refusals) = ctx
        .db
        .read(move |conn| {
            Ok((
                repo::folders::list(conn, Some(account_id))?
                    .iter()
                    .any(|folder| folder.id == locked_id),
                repo::folders::sync_refusals(conn, Some(account_id))?,
            ))
        })
        .await
        .unwrap();
    assert!(locked_listed);
    // The folder shows what the server said (#979).
    assert_eq!(
        refusals,
        HashMap::from([(locked_id, "NO [NOPERM] Permission denied".to_owned())])
    );
}

/// The reply a folder shows of the server's refusal goes once a sync of it
/// goes through, here as the user opens it (#979). The app hears of both.
#[tokio::test]
async fn a_refused_folder_shows_the_reply_until_a_sync_goes_through() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut refusing = true;
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "STATUS" | "SELECT" if refusing && command.contains("\"Locked\"") => {
                refusing = fields[1] == "STATUS";
                format!("{tag} NO [NOPERM] Permission denied\r\n")
            }
            "STATUS" if command.contains("\"Locked\"") => format!(
                "* STATUS Locked (MESSAGES 20 UIDNEXT 21 UNSEEN 0 UIDVALIDITY 7)\r\n\
                 {tag} OK status\r\n"
            ),
            "STATUS" => format!(
                "* STATUS INBOX (MESSAGES 3 UIDNEXT 10 UNSEEN 0 UIDVALIDITY 7)\r\n\
                 {tag} OK status\r\n"
            ),
            "SELECT" if command.contains("\"Locked\"") => format!(
                "* 20 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                 * OK [UIDNEXT 21] next\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            "SELECT" => format!(
                "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                 * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            "UID" if fields[2] == "FETCH" => format!("{tag} OK fetched\r\n"),
            "UID" if fields[2] == "SEARCH" => format!("* SEARCH\r\n{tag} OK searched\r\n"),
            "LIST" => format!(
                "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                 * LIST (\\HasNoChildren) \"/\" Locked\r\n\
                 {tag} OK list completed\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    let locked_id = ctx
        .db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            synced_folder(conn, account_id, "Locked", 21, 20, 0)
        })
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();
    let mut told = move || {
        std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| {
                matches!(event, CoreEvent::FolderRefusalsChanged { account_id: id } if *id == account_id)
            })
            .count()
    };
    let refusals = || {
        ctx.db
            .read(move |conn| repo::folders::sync_refusals(conn, Some(account_id)))
    };

    let mut session = connect(&ctx, &config).await.unwrap();
    let offered = imap::capabilities(&mut session).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    let mut listing = listed_now();
    let refused = run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listing,
        CycleMode {
            started: now_ms(),
            cycle: 1,
            foreground_only: false,
            immediate_follow_up: false,
            list_status: offered.list_status,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync::default(),
        },
    )
    .await;
    assert!(matches!(refused, Ok(false)), "{refused:?}");
    assert_eq!(
        refusals().await.unwrap(),
        HashMap::from([(locked_id, "NO [NOPERM] Permission denied".to_owned())])
    );
    assert_eq!(told(), 1);

    let opened = run_cycle(
        &ctx,
        &config,
        &mut session,
        &hist_tx,
        &mut None,
        &mut listing,
        CycleMode {
            started: now_ms(),
            cycle: 2,
            foreground_only: false,
            immediate_follow_up: false,
            list_status: offered.list_status,
            inbox_pushed: PushedChanges::default(),
            folders: FolderSync {
                checks: HashSet::from([locked_id]),
                ..FolderSync::default()
            },
        },
    )
    .await;
    assert!(matches!(opened, Ok(false)), "{opened:?}");
    imap::logout(session).await;
    server.await.unwrap();
    assert_eq!(refusals().await.unwrap(), HashMap::new());
    assert_eq!(told(), 1);
    let commands = commands.lock().unwrap().clone();
    assert_eq!(
        selected_folders(&commands),
        ["INBOX", "Locked", "INBOX", "Locked"]
    );
}

#[test]
fn the_folder_list_is_read_first_and_then_every_half_hour() {
    let start = tokio::time::Instant::now();
    let mut listing = FolderListing::default();
    assert!(listing.due(start));
    listing.listed_at = Some(start);
    assert!(!listing.due(start + FOLDER_LIST_INTERVAL - std::time::Duration::from_secs(1)));
    assert!(listing.due(start + FOLDER_LIST_INTERVAL));
}

#[test]
fn only_a_folder_refused_anew_calls_for_the_folder_list() {
    let mut listing = FolderListing::default();
    assert!(!listing.recheck(&[]));
    assert!(listing.recheck(&[7]));
    listing.refused_but_listed.insert(7);
    assert!(!listing.recheck(&[7]));
    assert!(listing.recheck(&[7, 8]));
}

/// The folders the body worker selects for empty batches from `batches`,
/// one after another on one connection. The server refuses Gone, and has
/// made Reset afresh since its mail was queued.
async fn body_batch_selects(batches: &[&str]) -> Vec<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "SELECT" if command.contains("\"Gone\"") => {
                format!("{tag} NO [NONEXISTENT] Unknown Mailbox: Gone\r\n")
            }
            "SELECT" => {
                let uid_validity = if command.contains("\"Reset\"") { 9 } else { 7 };
                format!(
                    "* 3 EXISTS\r\n* OK [UIDVALIDITY {uid_validity}] valid\r\n\
                     * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                )
            }
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, _inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let folders = ctx
        .db
        .write(move |conn| {
            let mut folders = HashMap::new();
            for name in ["Lists", "Gone", "Reset"] {
                folders.insert(name, synced_folder(conn, account_id, name, 10, 3, 0)?);
            }
            repo::folders::set_uid_state(conn, folders["Reset"], Some(8), Some(10))?;
            Ok(folders)
        })
        .await
        .unwrap();

    let mut session = connect(&ctx, &config).await.unwrap();
    let mut selected = None;
    for name in batches {
        let chunk = BodyChunk {
            folder_id: folders[name],
            folder_name: (*name).into(),
            uid_validity: Some(if *name == "Reset" { 8 } else { 7 }),
            items: Vec::new(),
        };
        let fetched = fetch_body_chunk(&ctx, &config, &mut session, &mut selected, &chunk).await;
        assert!(matches!(fetched, Ok(0)), "{name}");
    }
    imap::logout(session).await;
    server.await.unwrap();
    let commands = commands.lock().unwrap().clone();
    selected_folders(&commands)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// The body worker skips a batch from a folder the server turns down,
/// rather than splitting it over new connections, and the next batch
/// selects its folder again.
#[tokio::test]
async fn a_body_batch_from_a_refused_folder_is_skipped() {
    assert_eq!(
        body_batch_selects(&["Lists", "Gone", "Lists"]).await,
        ["Lists", "Gone", "Lists"]
    );
}

/// After opening a folder to find its UIDVALIDITY changed, the next batch
/// of the folder open before selects it again instead of reading its UIDs
/// in the other folder.
#[tokio::test]
async fn a_body_batch_after_a_new_uidvalidity_selects_its_folder_again() {
    assert_eq!(
        body_batch_selects(&["Lists", "Reset", "Lists"]).await,
        ["Lists", "Reset", "Lists"]
    );
}

/// History downloads go on past a folder the server turns down, on the same
/// connection.
#[tokio::test]
async fn history_backfill_goes_on_past_a_refused_folder() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "SELECT" if command.contains("\"Gone\"") => {
                format!("{tag} NO [NONEXISTENT] Unknown Mailbox: Gone\r\n")
            }
            "SELECT" => format!(
                "* 3 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                 * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, _inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    // Both still need their history; Gone comes first.
    ctx.db
        .write(move |conn| {
            repo::folders::upsert(conn, account_id, "Gone", Some("/"), None)?;
            repo::folders::upsert(conn, account_id, "Projects", Some("/"), None)?;
            Ok(())
        })
        .await
        .unwrap();

    let (nudge, rx) = mpsc::channel(1);
    let (pool_tx, _pool_rx) = mpsc::channel(1);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let worker = tokio::spawn(run_history_backfill(
        ctx.clone(),
        config.clone(),
        rx,
        pool_tx,
        settings_rx,
    ));
    nudge.send(()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), server)
        .await
        .expect("the history worker never signed out")
        .unwrap();
    drop(nudge);
    tokio::time::timeout(std::time::Duration::from_secs(5), worker)
        .await
        .expect("the history worker didn't stop")
        .unwrap();

    let commands = commands.lock().unwrap().clone();
    assert_eq!(selected_folders(&commands), ["Gone", "Projects"]);
    let sign_ins = commands
        .iter()
        .filter(|command| command.contains(" LOGIN "))
        .count();
    assert_eq!(sign_ins, 1, "{commands:?}");
}

/// A history worker whose copy of the settings is older than the store uses
/// the stored mail history. Its step then completes the folder, and the worker
/// doesn't search the folder again and again.
#[tokio::test]
async fn history_backfill_uses_the_stored_mail_history() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "SELECT" => format!(
                "* 0 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                 * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            "UID" if fields[2] == "SEARCH" => format!("* SEARCH\r\n{tag} OK searched\r\n"),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, mut config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    ctx.db
        .write(move |conn| repo::folders::set_backfill(conn, inbox.id, Some(10), false))
        .await
        .unwrap();
    store_history(&ctx, account_id, MailHistory::ThreeMonths).await;
    config.settings.mail_history = MailHistory::OneMonth;

    let (nudge, rx) = mpsc::channel(1);
    let (pool_tx, _pool_rx) = mpsc::channel(1);
    let (_settings, settings_rx) = watch::channel(config.settings.clone());
    let worker = tokio::spawn(run_history_backfill(
        ctx.clone(),
        config.clone(),
        rx,
        pool_tx,
        settings_rx,
    ));
    nudge.send(()).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), server)
        .await
        .expect("the history worker never signed out")
        .unwrap();
    drop(nudge);
    tokio::time::timeout(std::time::Duration::from_secs(5), worker)
        .await
        .expect("the history worker didn't stop")
        .unwrap();

    let commands = commands.lock().unwrap().clone();
    let searches = commands
        .iter()
        .filter(|command| command.contains("UID SEARCH SINCE"))
        .count();
    assert_eq!(searches, 1, "{commands:?}");
    let folder = ctx
        .db
        .read(move |conn| Ok(repo::folders::get(conn, inbox.id)?.unwrap()))
        .await
        .unwrap();
    assert!(folder.backfill_done);
}

/// Text outside ASCII goes to the server as a literal, as quoted strings
/// hold ASCII only (RFC 3501 section 4.3, #768). A server without LITERAL+
/// asks for each literal, and one with it takes them without asking. Only a
/// search with a literal asks the server what it takes.
#[tokio::test]
async fn a_server_search_sends_text_outside_ascii_as_literals() {
    for (offered, sent) in [
        (
            "IMAP4rev1 IDLE",
            "UID SEARCH CHARSET UTF-8 (TEXT {6}\r\n仕事 FROM \"ana\")\r\n",
        ),
        (
            "IMAP4rev1 IDLE LITERAL+",
            "UID SEARCH CHARSET UTF-8 (TEXT {6+}\r\n仕事 FROM \"ana\")\r\n",
        ),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::<String>::new()));
        let server = serve(listener, commands.clone(), move |command, fields| {
            let tag = fields[0];
            match fields[1] {
                "LOGIN" => format!("{tag} OK logged in\r\n"),
                "CAPABILITY" => format!("* CAPABILITY {offered}\r\n{tag} OK capability\r\n"),
                "SELECT" => format!(
                    "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n{tag} OK [READ-WRITE] selected\r\n"
                ),
                "UID" if fields[2] == "SEARCH" => format!("* SEARCH\r\n{tag} OK searched\r\n"),
                other => panic!("unexpected command {other}: {command:?}"),
            }
        });
        let (_dir, ctx, config, _) = deleted_mail_context(port).await;
        let mut session = connect(&ctx, &config).await.unwrap();
        let asked = |commands: &[String]| {
            commands
                .iter()
                .filter(|command| command.split_whitespace().nth(1) == Some("CAPABILITY"))
                .count()
        };
        let before = asked(&commands.lock().unwrap());
        for query in ["仕事 from:ana", "invoice"] {
            let tree = crate::search::parse(query).tree.unwrap();
            let hits = search_server(
                &ctx,
                &config,
                &mut session,
                &tree,
                &ServerSearchCursor::default(),
                3,
            )
            .await
            .unwrap();
            assert!(hits.message_ids.is_empty());
        }
        imap::logout(session).await;
        server.await.unwrap();

        let commands = commands.lock().unwrap().clone();
        let searches = commands
            .iter()
            .filter_map(|command| command.split_once(' '))
            .filter(|(_, command)| command.starts_with("UID SEARCH"))
            .map(|(_, command)| command)
            .collect::<Vec<_>>();
        assert_eq!(searches, [sent, "UID SEARCH TEXT \"invoice\"\r\n"]);
        assert_eq!(asked(&commands), before + 1, "{commands:?}");
    }
}

/// A server that can't search in UTF-8 says so with BADCHARSET (RFC 3501
/// section 6.4.4). The account's search stops there with the server's
/// reply. Searching again without the charset, or for the text cut down to
/// ASCII, would find mail the query doesn't match.
#[tokio::test]
async fn a_server_search_stops_where_the_server_cant_search_in_utf8() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 LITERAL+\r\n{tag} OK capability\r\n"),
            "SELECT" => format!(
                "* 1 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n{tag} OK [READ-WRITE] selected\r\n"
            ),
            "UID" if fields[2] == "SEARCH" => {
                format!("{tag} NO [BADCHARSET (US-ASCII)] Unknown charset\r\n")
            }
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });
    let (_dir, ctx, config, _) = deleted_mail_context(port).await;
    let account_id = config.id;
    ctx.db
        .write(move |conn| {
            repo::folders::upsert(conn, account_id, "Archive", Some("/"), Some(roles::ARCHIVE))?;
            Ok(())
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    let tree = crate::search::parse("仕事").tree.unwrap();
    let error = search_server(
        &ctx,
        &config,
        &mut session,
        &tree,
        &ServerSearchCursor::default(),
        3,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, CoreError::ImapRefused(reply) if reply.contains("[BADCHARSET]")),
        "{error:?}"
    );
    imap::logout(session).await;
    server.await.unwrap();

    let commands = commands.lock().unwrap().clone();
    let searches = commands
        .iter()
        .filter(|command| command.split_whitespace().nth(2) == Some("SEARCH"))
        .count();
    assert_eq!(searches, 1, "{commands:?}");
}

/// A server search brings a page of mail not kept here at a time, newest
/// first across the folders it covers, with the matches kept here that the
/// page passes. A page stops in each folder at one UID and the next goes on
/// below it, so no match is missed or found twice. Found mail isn't new
/// mail: the folders' sync positions stay where they were.
#[tokio::test]
async fn a_server_search_pages_through_the_folders_newest_first() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    // Each folder's matches and the day in March 2020 the server got them.
    let inbox: &[(u32, u32)] = &[(30, 5), (20, 3), (10, 1)];
    let archive: &[(u32, u32)] = &[(7, 4), (5, 2)];
    let mut selected = "";
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1 IDLE\r\n{tag} OK capability\r\n"),
            "SELECT" => {
                selected = ["INBOX", "Archive"]
                    .into_iter()
                    .find(|name| command.contains(&format!("\"{name}\"")))
                    .unwrap_or_else(|| panic!("searched another folder: {command:?}"));
                format!(
                    "* 40 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                     * OK [UIDNEXT 41] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                )
            }
            "UID" if fields[2] == "SEARCH" => {
                assert_eq!(
                    command.trim_end(),
                    format!("{tag} UID SEARCH (TEXT \"invoice\" FROM \"ana\")")
                );
                let found = if selected == "INBOX" { inbox } else { archive };
                let uids = found.iter().map(|(uid, _)| uid.to_string());
                format!(
                    "* SEARCH {}\r\n{tag} OK searched\r\n",
                    uids.collect::<Vec<_>>().join(" ")
                )
            }
            "UID" if fields[2] == "FETCH" => {
                let found = if selected == "INBOX" { inbox } else { archive };
                let asked = fields[3]
                    .split(',')
                    .map(|uid| uid.parse::<u32>().unwrap())
                    .collect::<Vec<_>>();
                let mut response = String::new();
                for (index, (uid, day)) in found
                    .iter()
                    .filter(|(uid, _)| asked.contains(uid))
                    .enumerate()
                {
                    let arrived = format!("INTERNALDATE \"{day:02}-Mar-2020 10:00:00 +0000\"");
                    if command.contains("HEADER.FIELDS") {
                        let header = format!(
                            "Message-ID: <{selected}-{uid}@example.test>\r\n\
                             From: Ana <ana@example.test>\r\n\
                             To: reader@example.test\r\n\
                             Subject: Invoice {uid}\r\n\
                             Date: {day} Mar 2020 10:00:00 +0000\r\n\r\n"
                        );
                        response.push_str(&format!(
                            "* {} FETCH (UID {uid} FLAGS (\\Seen) {arrived} RFC822.SIZE 200 \
                             BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT DATE)] {{{}}}\r\n\
                             {header})\r\n",
                            index + 1,
                            header.len()
                        ));
                    } else {
                        response
                            .push_str(&format!("* {} FETCH (UID {uid} {arrived})\r\n", index + 1));
                    }
                }
                format!("{response}{tag} OK fetched\r\n")
            }
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, inbox_folder) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox_folder.id;
    let (archive_id, kept_id) = ctx
        .db
        .write(move |conn| {
            let archive_id = repo::folders::upsert(
                conn,
                account_id,
                "Archive",
                Some("/"),
                Some(roles::ARCHIVE),
            )?;
            // Left out unless a search names it.
            repo::folders::upsert(conn, account_id, "Trash", Some("/"), Some(roles::TRASH))?;
            let kept_id = seed_unread(conn, account_id, inbox_id, 30)?;
            Ok((archive_id, kept_id))
        })
        .await
        .unwrap();

    let tree = crate::search::parse("invoice from:ana").tree.unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    let first = search_server(
        &ctx,
        &config,
        &mut session,
        &tree,
        &ServerSearchCursor::default(),
        3,
    )
    .await
    .unwrap();
    let next = first
        .next
        .clone()
        .expect("the search stopped after one page");
    let mut below = next.below.clone();
    below.sort_unstable();
    // Archive has nothing new left.
    let mut expected = vec![(inbox_id, 20), (archive_id, 5)];
    expected.sort_unstable();
    assert_eq!(below, expected);
    let second = search_server(&ctx, &config, &mut session, &tree, &next, 3)
        .await
        .unwrap();
    assert_eq!(second.next, None);
    imap::logout(session).await;
    server.await.unwrap();

    let commands = commands.lock().unwrap().clone();
    let mut headers_fetched = commands
        .iter()
        .filter(|command| command.contains("HEADER.FIELDS"))
        .map(|command| command.split_whitespace().nth(3).unwrap())
        .collect::<Vec<_>>();
    headers_fetched.sort_unstable();
    // 30 is kept here already.
    assert_eq!(headers_fetched, ["10", "20", "5,7"]);
    assert!(
        selected_folders(&commands)
            .iter()
            .all(|name| *name != "Trash")
    );

    assert!(first.message_ids.contains(&kept_id));
    let (first_found, second_found, archive_seen) = ctx
        .db
        .read(move |conn| {
            let place = |ids: &[i64]| -> crate::Result<Vec<(i64, i64)>> {
                let mut places = ids
                    .iter()
                    .map(|id| {
                        let row = repo::messages::get_row(conn, *id)?.unwrap();
                        Ok((row.folder_id.unwrap(), row.uid.unwrap()))
                    })
                    .collect::<crate::Result<Vec<_>>>()?;
                places.sort_unstable();
                Ok(places)
            };
            Ok((
                place(&first.message_ids)?,
                place(&second.message_ids)?,
                repo::folders::get(conn, archive_id)?.unwrap().last_seen_uid,
            ))
        })
        .await
        .unwrap();
    // The newest three not kept here, and 30 on the way.
    let mut expected = vec![
        (inbox_id, 30),
        (inbox_id, 20),
        (archive_id, 7),
        (archive_id, 5),
    ];
    expected.sort_unstable();
    assert_eq!(first_found, expected);
    assert_eq!(second_found, [(inbox_id, 10)]);
    assert_eq!(
        archive_seen, 0,
        "found mail moved the folder's sync position"
    );
}

async fn folder_account(dir: &std::path::Path, port: u16) -> (crate::Core, i64) {
    let core = crate::Core::start_mail_ui_with_credentials(
        Paths::for_tests(dir),
        Arc::new(credentials::DevelopmentFileCredentialStore::new(
            dir.join("credentials.json"),
        )),
    )
    .await
    .unwrap();
    let (config, _) = account_with_inbox(&core.sync_ctx(), port).await;
    let account = config.id;
    core.db
        .write(move |conn| repo::accounts::set_settings(conn, account, &config.settings))
        .await
        .unwrap();
    (core, account)
}

/// Before the next sync, even when the cached Inbox uses a slash.
#[tokio::test]
async fn a_new_imap_folder_keeps_the_root_delimiter_from_list() {
    for (wire, expected) in [("NIL", None), ("\".\"", Some("."))] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let server = serve(listener, commands.clone(), move |command, fields| {
            let tag = fields[0];
            match fields[1] {
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
                "LIST" => {
                    assert_eq!(&fields[2..], ["\"\"", "\"\""]);
                    format!("* LIST (\\Noselect) {wire} \"\"\r\n{tag} OK listed\r\n")
                }
                "LOGIN" | "CREATE" | "SUBSCRIBE" => format!("{tag} OK done\r\n"),
                _ => panic!("unexpected command {command:?}"),
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let (core, account) = folder_account(temp.path(), port).await;
        let id = core
            .create_folder_in(account, None, "Work/Q1".into())
            .await
            .unwrap();
        server.await.unwrap();
        let listed = core.list_folders(Some(account)).await.unwrap();
        let created = listed.iter().find(|f| f.id == id).unwrap();
        assert_eq!(created.delimiter.as_deref(), expected);
        assert_eq!(created.can_create_children, expected.is_some());
        assert!(
            commands
                .lock()
                .unwrap()
                .iter()
                .any(|line| line.contains(" CREATE \"Work/Q1\""))
        );
        if expected.is_none() {
            assert!(core.child_folder(account, Some(id), "Other").await.is_err());
            assert!(
                core.create_folder(account, Some(id), "Other".into())
                    .await
                    .is_err()
            );
        }
    }
}

#[tokio::test]
async fn an_imap_folder_list_must_give_an_unambiguous_root() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut first = true;
    let server = serve(listener, Default::default(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
            "LOGIN" => format!("{tag} OK done\r\n"),
            "LIST" if first => {
                first = false;
                format!("* LIST () \".\" \"\"\r\n* LIST () \"/\" \"\"\r\n{tag} OK listed\r\n")
            }
            "LIST" => format!("* LIST () NIL \"\"\r\n* LIST () \"/\" \"\"\r\n{tag} OK listed\r\n"),
            _ => panic!("unexpected command {command:?}"),
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let (core, account) = folder_account(temp.path(), port).await;
    let config = core.folder_account_config(account).await.unwrap();
    let mut session = core.connect_folder_imap(&config).await.unwrap();
    assert!(imap::root_delimiter(&mut session).await.is_err());
    assert!(imap::root_delimiter(&mut session).await.is_err());
    imap::logout(session).await;
    server.await.unwrap();
}

#[tokio::test]
async fn an_imap_folder_without_a_usable_root_reply_keeps_the_account_separator() {
    for (reply, cached, expected) in [
        ("OK no matches", Some("."), Some(".")),
        ("NO unavailable", Some("."), Some(".")),
        ("BAD unsupported", None, Some("/")),
        ("backslash", Some("."), Some(".")),
        ("NO unavailable", Some(""), None),
    ] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let server = serve(listener, commands.clone(), move |command, fields| {
            let tag = fields[0];
            match fields[1] {
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
                "LIST" if reply == "backslash" => {
                    format!("* LIST () \"\\\\\" \"\"\r\n{tag} OK listed\r\n")
                }
                "LIST" => format!("{tag} {reply}\r\n"),
                "LOGIN" | "CREATE" | "SUBSCRIBE" => format!("{tag} OK done\r\n"),
                _ => panic!("unexpected command {command:?}"),
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let (core, account) = folder_account(temp.path(), port).await;
        core.db
            .write(move |conn| {
                if let Some(delimiter) = cached {
                    conn.execute(
                        "UPDATE folders SET delimiter=NULLIF(?1, '') WHERE account_id=?2",
                        rusqlite::params![delimiter, account],
                    )?;
                } else {
                    conn.execute("DELETE FROM folders WHERE account_id=?1", [account])?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let id = core
            .create_folder_in(account, None, "Work".into())
            .await
            .unwrap();
        server.await.unwrap();
        let folders = core.list_folders(Some(account)).await.unwrap();
        let created = folders.iter().find(|f| f.id == id).unwrap();
        assert_eq!(created.delimiter.as_deref(), expected, "{reply}");
        assert_eq!(created.can_create_children, expected.is_some());
        assert_eq!(
            commands
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.contains(" CREATE \"Work\""))
                .count(),
            1
        );
    }
}

/// The server accepts the rename, but our cache still has a child at the
/// destination. The next sync must find an intact local tree.
#[tokio::test]
async fn a_conflicting_child_rolls_back_the_local_folder_rename() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let server = serve(listener, commands.clone(), |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
            "LOGIN" | "LSUB" | "RENAME" => format!("{tag} OK done\r\n"),
            _ => panic!("unexpected command {command:?}"),
        }
    });
    let temp = tempfile::tempdir().unwrap();
    let (core, account) = folder_account(temp.path(), port).await;
    let folder = core
        .db
        .write(move |conn| {
            let add = |path| repo::folders::upsert(conn, account, path, Some("/"), None);
            let parent = add("Work")?;
            add("Work/Receipts")?;
            add("New/Receipts")?;
            Ok(parent)
        })
        .await
        .unwrap();
    let paths = || async {
        core.list_folders(Some(account))
            .await
            .unwrap()
            .into_iter()
            .map(|f| (f.id, f.path))
            .collect::<Vec<_>>()
    };
    let before = paths().await;
    let error = core.rename_folder(folder, "New".into()).await.unwrap_err();
    server.await.unwrap();
    assert!(matches!(error, crate::CoreError::Db(_)), "{error}");
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .any(|line| line.contains(" RENAME \"Work\" \"New\""))
    );
    assert_eq!(paths().await, before);
}

/// A NIL delimiter makes the slashes in both names ordinary characters.
/// Changing one mailbox must leave the other and its subscription alone.
#[tokio::test]
async fn a_flat_imap_folder_has_no_descendants() {
    for rename in [true, false] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let server = serve(listener, commands.clone(), |command, fields| {
            let tag = fields[0];
            match fields[1] {
                "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
                "LSUB" => format!(
                    "* LSUB () NIL \"Work/Q1\"\r\n* LSUB () NIL \"Work/Q1/Other\"\r\n{tag} OK listed\r\n"
                ),
                "LOGIN" | "RENAME" | "SUBSCRIBE" | "UNSUBSCRIBE" | "DELETE" => {
                    format!("{tag} OK done\r\n")
                }
                _ => panic!("unexpected command {command:?}"),
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let (core, account) = folder_account(temp.path(), port).await;
        let (folder, other) = core
            .db
            .write(move |conn| {
                Ok((
                    repo::folders::upsert(conn, account, "Work/Q1", None, None)?,
                    repo::folders::upsert(conn, account, "Work/Q1/Other", None, None)?,
                ))
            })
            .await
            .unwrap();
        if rename {
            core.rename_folder(folder, "Trips/Q1".into()).await.unwrap();
        } else {
            core.delete_folder(folder).await.unwrap();
        }
        server.await.unwrap();
        let listed = core.list_folders(Some(account)).await.unwrap();
        let name = |id| listed.iter().find(|f| f.id == id).map(|f| f.path.as_str());
        assert_eq!(name(folder), rename.then_some("Trips/Q1"));
        assert_eq!(name(other), Some("Work/Q1/Other"));
        let commands = commands.lock().unwrap();
        let changes = commands
            .iter()
            .filter_map(|line| line.trim_end().split_once(' '))
            .map(|(_, command)| command)
            .filter(|command| {
                !command.starts_with("LOGIN ") && !matches!(*command, "CAPABILITY" | "LOGOUT")
            })
            .collect::<Vec<_>>();
        if rename {
            assert_eq!(
                changes,
                [
                    "LSUB \"\" \"Work/Q1\"",
                    "RENAME \"Work/Q1\" \"Trips/Q1\"",
                    "SUBSCRIBE \"Trips/Q1\"",
                    "UNSUBSCRIBE \"Work/Q1\"",
                ]
            );
        } else {
            assert_eq!(changes, ["DELETE \"Work/Q1\"", "UNSUBSCRIBE \"Work/Q1\""]);
        }
    }
}

/// Issue #371: a server can list thousands of shared folders. With
/// subscribed folders only, the account lists the folders the user
/// subscribed to, the Inbox, a folder for each purpose mail is filed into,
/// and those its rules file into. The others go from this device with their
/// mail, unless queued work still involves them, and LIST-STATUS asks the
/// server about the listed folders alone.
#[tokio::test]
async fn subscribed_folders_only_lists_and_syncs_just_those() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!(
                "* CAPABILITY IMAP4rev1 LIST-EXTENDED LIST-STATUS\r\n{tag} OK capability\r\n"
            ),
            "LIST" if command.contains(" RETURN ") => format!(
                "* LIST () \"/\" INBOX\r\n\
                 * STATUS INBOX (MESSAGES 1 UIDNEXT 2 UNSEEN 0 UIDVALIDITY 7)\r\n\
                 {tag} OK list completed\r\n"
            ),
            "LIST" => format!(
                "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                 * LIST (\\HasNoChildren) \"/\" Projects\r\n\
                 * LIST (\\Noselect \\HasChildren) \"/\" Shared\r\n\
                 * LIST (\\HasChildren) \"/\" \"Shared/alice\"\r\n\
                 * LIST (\\HasNoChildren) \"/\" \"Shared/alice/Reports\"\r\n\
                 * LIST (\\HasNoChildren) \"/\" \"Shared/alice/Trash\"\r\n\
                 * LIST (\\HasNoChildren) \"/\" \"Shared/bob\"\r\n\
                 * LIST (\\HasNoChildren \\Trash) \"/\" Bin\r\n\
                 * LIST (\\HasNoChildren) \"/\" Receipts\r\n\
                 * LIST (\\HasNoChildren) \"/\" Busy\r\n\
                 {tag} OK list completed\r\n"
            ),
            // A subscription can outlive its folder.
            "LSUB" => format!(
                "* LSUB () \"/\" Projects\r\n\
                 * LSUB () \"/\" \"Shared/alice/Reports\"\r\n\
                 * LSUB () \"/\" Gone\r\n\
                 {tag} OK lsub completed\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, _inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let (alice_mail, bob_id, bob_mail, busy_id) = ctx
        .db
        .write(move |conn| {
            let alice_id = synced_folder(conn, account_id, "Shared/alice", 2, 1, 1)?;
            let alice_mail = seed_unread(conn, account_id, alice_id, 1)?;
            let bob_id = synced_folder(conn, account_id, "Shared/bob", 2, 1, 1)?;
            let bob_mail = seed_unread(conn, account_id, bob_id, 1)?;
            let busy_id = synced_folder(conn, account_id, "Busy", 2, 1, 1)?;
            let busy_mail = seed_unread(conn, account_id, busy_id, 1)?;
            repo::actions::enqueue(
                conn,
                account_id,
                "markRead",
                Some(busy_mail),
                None,
                &serde_json::json!({}),
                None,
            )?;
            let receipts_id = synced_folder(conn, account_id, "Receipts", 2, 1, 1)?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(account_id),
                    name: "Receipts".into(),
                    enabled: false,
                    match_all: true,
                    conditions: Vec::new(),
                    actions: vec![RuleAction::Move {
                        folder: receipts_id,
                    }],
                    stop: true,
                },
                0,
            )?;
            Ok((alice_mail, bob_id, bob_mail, busy_id))
        })
        .await
        .unwrap();
    let mut events = ctx.bus.subscribe();

    let mut session = connect(&ctx, &config).await.unwrap();
    discover_folders(&ctx, &config, &mut session, true)
        .await
        .unwrap();
    let listed = ctx
        .db
        .read(move |conn| repo::folders::list(conn, Some(account_id)))
        .await
        .unwrap();
    let mut paths = listed
        .iter()
        .map(|folder| (folder.path.as_str(), folder.selectable))
        .collect::<Vec<_>>();
    paths.sort();
    assert_eq!(
        paths,
        [
            ("Bin", true),
            // Queued work still involves it.
            ("Busy", true),
            ("INBOX", true),
            ("Projects", true),
            ("Receipts", true),
            ("Shared", false),
            // Only the container of a subscribed folder now.
            ("Shared/alice", false),
            ("Shared/alice/Reports", true),
        ]
    );
    assert!(listed.iter().any(|folder| folder.id == busy_id));
    assert!(matches!(events.try_recv(), Ok(CoreEvent::SyncProgress(_))));
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::MailUpdated { .. })
    ));
    ctx.db
        .read(move |conn| {
            assert!(repo::messages::get_row(conn, alice_mail)?.is_none());
            assert!(repo::messages::get_row(conn, bob_mail)?.is_none());
            assert!(repo::folders::get(conn, bob_id)?.is_none());
            Ok(())
        })
        .await
        .unwrap();

    // Each cycle asks about the listed folders alone.
    let synced = listed
        .iter()
        .filter(|folder| folder.selectable)
        .collect::<Vec<_>>();
    let mut listing = FolderListing {
        subscribed_only: true,
        ..listed_now()
    };
    let reported = report_folders(&mut session, &synced, true, &mut listing).await;
    assert!(reported.contains_key("INBOX"));

    // Showing every folder again lists the others anew.
    discover_folders(&ctx, &config, &mut session, false)
        .await
        .unwrap();
    imap::logout(session).await;
    server.await.unwrap();
    let listed = ctx
        .db
        .read(move |conn| repo::folders::list(conn, Some(account_id)))
        .await
        .unwrap();
    assert!(listed.iter().any(|folder| folder.path == "Shared/bob"));
    assert!(
        listed
            .iter()
            .any(|folder| folder.path == "Shared/alice/Trash")
    );

    let commands = commands.lock().unwrap().clone();
    let status = commands
        .iter()
        .find(|command| command.contains(" RETURN "))
        .unwrap();
    assert!(
        status.starts_with(&format!(
            "{} LIST \"\" (",
            status.split_whitespace().next().unwrap()
        )),
        "{status:?}"
    );
    for path in [
        "INBOX",
        "Projects",
        "Shared/alice/Reports",
        "Bin",
        "Receipts",
        "Busy",
    ] {
        assert!(status.contains(&format!("\"{path}\"")), "{status:?}");
    }
    assert!(
        !status.contains("bob") && !status.contains('*'),
        "{status:?}"
    );
    assert_eq!(
        commands
            .iter()
            .filter(|command| command.split_whitespace().nth(1) == Some("LSUB"))
            .count(),
        1,
        "only the subscribed-only listing reads subscriptions: {commands:?}"
    );
}

/// A folder chosen for a role such as Sent keeps it each time the folder
/// list is read, and is listed with subscribed folders only though not
/// subscribed (#252). So are the folders of the Archive by date.
#[tokio::test]
async fn folders_chosen_for_roles_keep_them_when_folders_are_listed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands, move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
            "LSUB" => format!("* LSUB () \"/\" Projects\r\n{tag} OK lsub completed\r\n"),
            "LIST" => format!(
                "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                 * LIST (\\HasNoChildren \\Sent) \"/\" Sent\r\n\
                 * LIST (\\HasNoChildren) \"/\" Gesendet\r\n\
                 * LIST (\\HasNoChildren) \"/\" Projects\r\n\
                 * LIST (\\HasNoChildren) \"/\" Shared\r\n\
                 * LIST (\\HasChildren \\Archive) \"/\" Archive\r\n\
                 * LIST (\\HasNoChildren) \"/\" Archive/2026\r\n\
                 * LIST (\\HasNoChildren) \"/\" Archive/Projects\r\n\
                 {tag} OK list completed\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });
    let (_dir, ctx, config, _inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    ctx.db
        .write(move |conn| {
            let mut config = repo::accounts::get_config(conn, account_id)?.unwrap();
            config
                .settings
                .folder_roles
                .insert(roles::SENT.into(), "Gesendet".into());
            config.settings.archived_by_date = true;
            repo::accounts::set_settings(conn, account_id, &config.settings)?;
            let archive = Some(roles::ARCHIVE);
            let archive = repo::folders::upsert(conn, account_id, "Archive", Some("/"), archive)?;
            for path in ["Archive/2026", "Archive/Projects"] {
                let folder = repo::folders::upsert(conn, account_id, path, Some("/"), None)?;
                repo::folders::set_parent(conn, folder, Some(archive))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let mut session = connect(&ctx, &config).await.unwrap();
    // Each reading gives the folders the server's roles first.
    for _ in 0..2 {
        discover_folders(&ctx, &config, &mut session, true)
            .await
            .unwrap();
    }
    imap::logout(session).await;
    server.await.unwrap();
    let (sent, mut paths) = ctx
        .db
        .read(move |conn| {
            Ok((
                repo::folders::by_role(conn, account_id, roles::SENT)?.map(|folder| folder.path),
                repo::folders::list(conn, Some(account_id))?
                    .into_iter()
                    .map(|folder| folder.path)
                    .collect::<Vec<_>>(),
            ))
        })
        .await
        .unwrap();
    assert_eq!(sent.as_deref(), Some("Gesendet"));
    paths.sort();
    let archives = ["Archive", "Archive/2026"];
    assert_eq!(paths[..2], archives);
    assert_eq!(paths[2..], ["Gesendet", "INBOX", "Projects", "Sent"]);
}

/// The folders listed with subscribed folders only from a server that turns
/// down LSUB, which RFC 9051 deprecates, and answers LIST (SUBSCRIBED) or
/// not, by path, with the commands it got.
async fn listed_without_lsub(list_subscribed: bool) -> (Vec<String>, Vec<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => {
                format!("* CAPABILITY IMAP4rev1 IMAP4rev2 LIST-EXTENDED\r\n{tag} OK capability\r\n")
            }
            "LSUB" => format!("{tag} BAD unknown command\r\n"),
            "LIST" if command.contains("(SUBSCRIBED)") && list_subscribed => format!(
                "* LIST (\\Subscribed) \"/\" Projects\r\n\
                 * LIST (\\Subscribed \\NonExistent) \"/\" Archive\r\n\
                 {tag} OK list completed\r\n"
            ),
            "LIST" if command.contains("(SUBSCRIBED)") => {
                format!("{tag} BAD unknown selection option\r\n")
            }
            "LIST" => format!(
                "* LIST (\\HasNoChildren) \"/\" INBOX\r\n\
                 * LIST (\\HasNoChildren) \"/\" Projects\r\n\
                 * LIST (\\HasNoChildren) \"/\" Archive2\r\n\
                 * LIST (\\HasNoChildren) \"/\" Shared\r\n\
                 {tag} OK list completed\r\n"
            ),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });
    let (_dir, ctx, config, _inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let mut session = connect(&ctx, &config).await.unwrap();
    discover_folders(&ctx, &config, &mut session, true)
        .await
        .unwrap();
    imap::logout(session).await;
    server.await.unwrap();
    let mut paths = ctx
        .db
        .read(move |conn| repo::folders::list(conn, Some(account_id)))
        .await
        .unwrap()
        .into_iter()
        .map(|folder| folder.path)
        .collect::<Vec<_>>();
    paths.sort();
    let commands = commands.lock().unwrap().clone();
    (paths, commands)
}

#[tokio::test]
async fn subscriptions_come_from_list_subscribed_when_lsub_is_refused() {
    let (paths, commands) = listed_without_lsub(true).await;
    assert_eq!(paths, ["INBOX", "Projects"]);
    assert!(
        commands
            .iter()
            .any(|command| command.contains(" LIST (SUBSCRIBED) \"\" \"*\"")),
        "{commands:?}"
    );
}

/// A server that keeps no subscriptions has every folder listed rather than
/// stop the account's sync.
#[tokio::test]
async fn without_subscriptions_on_the_server_every_folder_is_listed() {
    let (paths, _) = listed_without_lsub(false).await;
    assert_eq!(paths, ["Archive2", "INBOX", "Projects", "Shared"]);
}

/// A server that turns down every sign-in with `reply`, counting them.
pub(super) async fn refusing_server(
    reply: &'static str,
) -> (u16, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let sign_ins = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = sign_ins.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let counted = counted.clone();
            tokio::spawn(async move {
                let Ok(tls) = tls_acceptor().accept(tcp).await else {
                    return;
                };
                let mut stream = BufReader::new(tls);
                if stream.write_all(b"* OK fixture ready\r\n").await.is_err() {
                    return;
                }
                loop {
                    let mut line = String::new();
                    if !matches!(stream.read_line(&mut line).await, Ok(1..)) {
                        return;
                    }
                    let fields: Vec<_> = line.split_whitespace().collect();
                    let (Some(tag), Some(command)) = (fields.first(), fields.get(1)) else {
                        return;
                    };
                    let response = match command.to_ascii_uppercase().as_str() {
                        "CAPABILITY" => {
                            format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n")
                        }
                        "LOGIN" => {
                            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            format!("{tag} {reply}\r\n")
                        }
                        "LOGOUT" => format!("* BYE closing\r\n{tag} OK logout\r\n"),
                        _ => format!("{tag} BAD unexpected\r\n"),
                    };
                    if stream.write_all(response.as_bytes()).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    (port, sign_ins)
}

/// Waits until the account waits for its server, and returns until when.
async fn throttled(
    events: &mut tokio::sync::broadcast::Receiver<CoreEvent>,
    account_id: i64,
) -> i64 {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Ok(CoreEvent::AccountState {
                account_id: id,
                sync_state,
                sync_retry_at: Some(at),
                ..
            }) = events.recv().await
                && id == account_id
                && sync_state == "throttled"
            {
                return at;
            }
        }
    })
    .await
    .expect("the account never waited for its server")
}

/// The sync actor of `config`, with channels to it.
pub(super) fn spawn_actor(
    ctx: &SyncCtx,
    config: &AccountConfig,
) -> (mpsc::Sender<SyncCmd>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel(8);
    let (pool_tx, _) = mpsc::channel(1);
    let (hist_tx, _) = mpsc::channel(1);
    let (_, settings_rx) = watch::channel(config.settings.clone());
    let actor = tokio::spawn(run_actor(
        ctx.clone(),
        config.clone(),
        rx,
        pool_tx,
        hist_tx,
        settings_rx,
        FolderChecks::default(),
    ));
    (tx, actor)
}

pub(super) async fn check_now(tx: &mpsc::Sender<SyncCmd>) -> std::result::Result<(), String> {
    let (done, answer) = oneshot::channel();
    tx.send(SyncCmd::SyncNow {
        complete: Some(done),
    })
    .await
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), answer)
        .await
        .expect("the check was never answered")
        .unwrap()
}

#[tokio::test]
async fn an_imap_account_is_back_soon_after_its_server() {
    let server = crate::sync::outage::Outage::start().await;
    let (_dir, ctx, config, _) = deleted_mail_context(server.port).await;
    let (tx, actor) = spawn_actor(&ctx, &config);
    server
        .passes(&ctx, config.id, || {
            tx.try_send(SyncCmd::RunActions).unwrap()
        })
        .await;
    actor.abort();
}

#[tokio::test]
async fn an_imap_account_tries_once_the_network_is_back() {
    let server = crate::sync::outage::Outage::start().await;
    let (_dir, ctx, config, _) = deleted_mail_context(server.port).await;
    let (tx, actor) = spawn_actor(&ctx, &config);
    server
        .is_tried_once_the_network_is_back(&ctx.db, || tx.try_send(SyncCmd::NetworkBack).unwrap())
        .await;
    actor.abort();
}

#[tokio::test]
async fn an_imap_account_checks_as_often_as_it_should_in_an_outage() {
    let server = crate::sync::outage::Outage::start().await;
    let (_dir, ctx, mut config, _) = deleted_mail_context(server.port).await;
    config.settings.check_interval = crate::models::CheckInterval::Minutes(1);
    crate::db::testutil::store_settings(&ctx.db, &config).await;
    let (_tx, actor) = spawn_actor(&ctx, &config);
    server.is_tried_each_minute(&ctx.db).await;
    actor.abort();
}

/// After the server refused the account's sign-in, work in the background
/// doesn't sign in again until the wait is over or the account gets new
/// credentials: servers lock accounts, and fail2ban bans addresses, that
/// keep failing.
#[tokio::test]
async fn a_refused_sign_in_holds_work_in_the_background_back() {
    let (port, sign_ins) =
        refusing_server("NO [AUTHENTICATIONFAILED] Authentication failed.").await;
    let (_dir, ctx, config, _) = deleted_mail_context(port).await;
    let pace = ctx.pace.account(config.id);
    let tries = || sign_ins.load(std::sync::atomic::Ordering::SeqCst);

    let refused = connect(&ctx, &config).await.map(|_| ()).unwrap_err();
    assert!(matches!(refused, CoreError::Auth(_)), "{refused}");
    assert_eq!(tries(), 1);
    assert!(pace.waits_to_sign_in());

    // Work in the background doesn't ask the server in the meantime.
    for _ in 0..3 {
        let waiting = connect_in_background(&ctx, &config, Traffic::Little)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(matches!(waiting, CoreError::NeedsReauth), "{waiting}");
    }
    assert_eq!(tries(), 1);

    // New credentials let it sign in again at once.
    pace.signed_in();
    let _ = connect_in_background(&ctx, &config, Traffic::Little).await;
    assert_eq!(tries(), 2);
    assert!(pace.waits_to_sign_in());
}

#[tokio::test]
async fn an_account_with_too_many_connections_waits_and_opens_fewer() {
    // Gmail's words when an account has too many connections open.
    let (port, sign_ins) =
        refusing_server("NO [ALERT] Too many simultaneous connections. (Failure)").await;
    let (_dir, ctx, config, _) = deleted_mail_context(port).await;
    let account_id = config.id;
    let mut events = ctx.bus.subscribe();
    let (tx, actor) = spawn_actor(&ctx, &config);

    // The account waits a minute, give or take a quarter, and says so.
    let retry_at = throttled(&mut events, account_id).await;
    assert!(
        (44_000..=76_000).contains(&(retry_at - now_ms())),
        "{retry_at}"
    );
    let account = ctx
        .db
        .read(move |conn| repo::accounts::get(conn, account_id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(account.sync_state, "throttled");
    assert_eq!(account.sync_retry_at, Some(retry_at));
    assert!(
        account
            .sync_error
            .is_some_and(|error| error.contains("Too many simultaneous connections"))
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(sign_ins.load(std::sync::atomic::Ordering::SeqCst), 1);

    // Sync chose that wait, so a check someone asks for goes ahead. The
    // server still refuses, and the next wait is twice as long.
    let answer = check_now(&tx).await.unwrap_err();
    assert!(
        answer.contains("Too many simultaneous connections"),
        "{answer}"
    );
    assert_eq!(sign_ins.load(std::sync::atomic::Ordering::SeqCst), 2);
    let retry_at = throttled(&mut events, account_id).await;
    assert!(
        (89_000..=151_000).contains(&(retry_at - now_ms())),
        "{retry_at}"
    );
    // Each refusal leaves the account one fewer connection for work in the
    // background, down to one.
    assert_eq!(ctx.pace.account(account_id).bulk_allowed(), 1);

    tx.send(SyncCmd::Shutdown).await.unwrap();
    actor.await.unwrap();
}

#[tokio::test]
async fn a_wait_the_server_named_is_kept_when_someone_asks_for_a_check() {
    // Exchange Online names its wait.
    let (port, sign_ins) =
        refusing_server("NO Request is throttled. Suggested Backoff Time: 600000 milliseconds")
            .await;
    let (_dir, ctx, config, _) = deleted_mail_context(port).await;
    let mut events = ctx.bus.subscribe();
    let (tx, actor) = spawn_actor(&ctx, &config);

    let retry_at = throttled(&mut events, config.id).await;
    assert!(
        (599_000..=631_000).contains(&(retry_at - now_ms())),
        "{retry_at}"
    );
    // The check is answered at once with why the account waits, and the
    // server isn't asked again.
    let answer = check_now(&tx).await.unwrap_err();
    assert!(answer.contains("Suggested Backoff Time"), "{answer}");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(sign_ins.load(std::sync::atomic::Ordering::SeqCst), 1);

    tx.send(SyncCmd::Shutdown).await.unwrap();
    actor.await.unwrap();
}

/// A folder synced again can have more new mail than one cycle has time for.
/// Each cycle asks once which mail is new and reads what it can of it. The
/// cycles follow each other until it has all of it, also after a restart, and
/// don't wait for the next check, which some accounts never make.
#[tokio::test]
async fn a_folder_with_much_new_mail_goes_on_in_the_next_cycle() {
    let last = 2 * HEADER_CHUNK + 1;
    for restarted in [false, true] {
        let commands = Arc::<Mutex<Vec<String>>>::default();
        // The first answer takes all the time of its cycle.
        let slow = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let (_dir, mut ctx, mut config, inbox) = deleted_mail_context(1).await;
        let mut server;
        let (account_id, inbox_id) = (config.id, inbox.id);
        let lists_id = ctx
            .db
            .write(move |conn| {
                repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
                repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
                synced_folder(conn, account_id, "Lists", 1, 0, 0)
            })
            .await
            .unwrap();
        let serve_lists = async || {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let slow = slow.clone();
            let server = serve(listener, commands.clone(), move |command, fields| {
                let tag = fields[0];
                match fields[1] {
                    "LOGIN" => format!("{tag} OK logged in\r\n"),
                    "CAPABILITY" => {
                        format!("* CAPABILITY IMAP4rev1 LIST-STATUS\r\n{tag} OK capability\r\n")
                    }
                    "LIST" => format!(
                        "* LIST () \"/\" INBOX\r\n\
                         * STATUS INBOX (MESSAGES 0 UIDNEXT 10 UNSEEN 0 UIDVALIDITY 7)\r\n\
                         * LIST () \"/\" Lists\r\n\
                         * STATUS Lists (MESSAGES {last} UIDNEXT {} UNSEEN {last} UIDVALIDITY 7)\r\n\
                         {tag} OK list completed\r\n",
                        last + 1
                    ),
                    "SELECT" => {
                        let (exists, uid_next) = if command.contains("INBOX") {
                            (0, 10)
                        } else {
                            (last, last + 1)
                        };
                        format!(
                            "* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                             * OK [UIDNEXT {uid_next}] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                        )
                    }
                    "UID" if fields[2] == "SEARCH" => {
                        let from: usize = command
                            .split_once("UID SEARCH UID ")
                            .and_then(|(_, range)| range.split_once(':'))
                            .map_or(1, |(from, _)| from.parse().unwrap());
                        let uids: Vec<_> = (from..=last).map(|uid| uid.to_string()).collect();
                        format!("* SEARCH {}\r\n{tag} OK searched\r\n", uids.join(" "))
                    }
                    "UID" if fields[2] == "FETCH" => {
                        if slow.swap(false, std::sync::atomic::Ordering::Relaxed) {
                            std::thread::sleep(crate::queue::MAX_SLICE_DURATION);
                        }
                        let uids = fields[3].split(',').flat_map(|part| {
                            let (from, to) = part.split_once(':').unwrap_or((part, part));
                            from.parse::<u32>().unwrap()..=to.parse().unwrap()
                        });
                        let replies: String = uids.map(|uid| header_reply(uid, uid)).collect();
                        format!("{replies}{tag} OK fetched\r\n")
                    }
                    other => panic!("unexpected command {other}: {command:?}"),
                }
            });
            (port, server)
        };
        (config.incoming_port, server) = serve_lists().await;
        let mut session = connect(&ctx, &config).await.unwrap();
        let (hist_tx, _hist_rx) = mpsc::channel(1);
        let mut remaining = Vec::new();
        for cycle in 1..=2 {
            if restarted && cycle == 2 {
                imap::logout(session).await;
                server.await.unwrap();
                ctx.pace = Default::default();
                (config.incoming_port, server) = serve_lists().await;
                session = connect(&ctx, &config).await.unwrap();
            }
            remaining.push(
                run_cycle(
                    &ctx,
                    &config,
                    &mut session,
                    &hist_tx,
                    &mut None,
                    &mut listed_now(),
                    CycleMode {
                        started: now_ms(),
                        cycle,
                        foreground_only: false,
                        immediate_follow_up: !restarted && cycle > 1,
                        list_status: true,
                        inbox_pushed: PushedChanges::default(),
                        folders: FolderSync::default(),
                    },
                )
                .await
                .unwrap(),
            );
        }
        // Each cycle tells the worker if the next one must follow at once.
        assert_eq!(remaining, [true, false]);
        assert_eq!(stored_uids(&ctx, lists_id).await.len(), last);
        let searches = commands
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("UID SEARCH UID "))
            .count();
        assert_eq!(searches, 2);
        imap::logout(session).await;
        server.await.unwrap();
    }
}

/// A folder synced again is checked by a worker whose copy of the settings
/// still leaves it out.
#[tokio::test]
async fn a_cycle_uses_the_stored_choice_of_folders() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (opened, mut lists_opened) = mpsc::unbounded_channel();
    let _server = serve(listener, Arc::default(), move |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => format!("* CAPABILITY IMAP4rev1\r\n{tag} OK capability\r\n"),
            "LIST" => format!(
                "* LIST () \"/\" INBOX\r\n* LIST () \"/\" Lists\r\n{tag} OK list completed\r\n"
            ),
            "SELECT" => {
                if command.contains("Lists") {
                    let _ = opened.send(());
                }
                format!(
                    "* 0 EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                     * OK [UIDNEXT 10] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                )
            }
            _ => format!("{tag} OK done\r\n"),
        }
    });
    let (_dir, ctx, mut config, _) = deleted_mail_context(port).await;
    // The store leaves no folder out.
    config.settings.unsynced_folders.insert("Lists".into());
    let (_commands, actor) = spawn_actor(&ctx, &config);
    tokio::time::timeout(std::time::Duration::from_secs(10), lists_opened.recv())
        .await
        .expect("the folder was never checked")
        .unwrap();
    actor.abort();
}

/// A folder this device leaves out of its sync isn't opened by a cycle,
/// though the server reports a change in it, until it's opened in the app,
/// which checks it in full (#253).
#[tokio::test]
async fn folders_left_out_of_sync_wait_until_they_are_opened() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = serve(listener, commands.clone(), |command, fields| {
        let tag = fields[0];
        match fields[1] {
            "LOGIN" => format!("{tag} OK logged in\r\n"),
            "CAPABILITY" => {
                format!("* CAPABILITY IMAP4rev1 IDLE LIST-STATUS\r\n{tag} OK capability\r\n")
            }
            "LIST" => format!(
                "* LIST () \"/\" INBOX\r\n\
                 * STATUS INBOX (MESSAGES 3 UIDNEXT 10 UNSEEN 1 UIDVALIDITY 7)\r\n\
                 * LIST () \"/\" Groups\r\n\
                 * STATUS Groups (MESSAGES 50 UIDNEXT 51 UNSEEN 4 UIDVALIDITY 7)\r\n\
                 * LIST () \"/\" Lists\r\n\
                 * STATUS Lists (MESSAGES 50 UIDNEXT 51 UNSEEN 4 UIDVALIDITY 7)\r\n\
                 {tag} OK list completed\r\n"
            ),
            "SELECT" => {
                let (exists, uid_next) = if command.contains("INBOX") {
                    (3, 10)
                } else {
                    (50, 51)
                };
                format!(
                    "* {exists} EXISTS\r\n* OK [UIDVALIDITY 7] valid\r\n\
                     * OK [UIDNEXT {uid_next}] next\r\n{tag} OK [READ-WRITE] selected\r\n"
                )
            }
            "UID" if fields[2] == "FETCH" => {
                assert!(command.contains("FLAGS"), "{command:?}");
                format!("* 1 FETCH (UID 50 FLAGS (\\Seen))\r\n{tag} OK fetched\r\n")
            }
            "UID" if fields[2] == "SEARCH" => format!("* SEARCH 50\r\n{tag} OK searched\r\n"),
            other => panic!("unexpected command {other}: {command:?}"),
        }
    });

    let (_dir, ctx, config, inbox) = deleted_mail_context(port).await;
    let account_id = config.id;
    let inbox_id = inbox.id;
    let (groups_mail, lists_id, lists_mail) = ctx
        .db
        .write(move |conn| {
            repo::folders::set_uid_state(conn, inbox_id, Some(7), Some(10))?;
            repo::folders::set_last_seen_uid(conn, inbox_id, 9)?;
            let groups_id = synced_folder(conn, account_id, "Groups", 51, 50, 5)?;
            let lists_id = synced_folder(conn, account_id, "Lists", 51, 50, 5)?;
            Ok((
                seed_unread(conn, account_id, groups_id, 50)?,
                lists_id,
                seed_unread(conn, account_id, lists_id, 50)?,
            ))
        })
        .await
        .unwrap();
    let read = |message_id: i64| {
        let ctx = ctx.clone();
        async move {
            ctx.db
                .read(move |conn| Ok(repo::messages::get_row(conn, message_id)?.unwrap().is_read))
                .await
                .unwrap()
        }
    };

    let mut session = connect(&ctx, &config).await.unwrap();
    let (hist_tx, _hist_rx) = mpsc::channel(1);
    let unsynced = std::collections::BTreeSet::from(["Lists".to_owned()]);
    for (cycle, checks) in [(1, HashSet::new()), (2, HashSet::from([lists_id]))] {
        run_cycle(
            &ctx,
            &config,
            &mut session,
            &hist_tx,
            &mut None,
            &mut listed_now(),
            CycleMode {
                started: now_ms(),
                cycle,
                foreground_only: false,
                immediate_follow_up: false,
                list_status: true,
                inbox_pushed: PushedChanges::default(),
                folders: FolderSync {
                    unsynced: unsynced.clone(),
                    checks,
                },
            },
        )
        .await
        .unwrap();
        if cycle == 1 {
            assert_eq!(
                selected_folders(&commands.lock().unwrap()),
                ["INBOX", "Groups"]
            );
            assert!(read(groups_mail).await);
            assert!(!read(lists_mail).await);
        }
    }
    imap::logout(session).await;
    server.await.unwrap();
    assert!(selected_folders(&commands.lock().unwrap()).contains(&"Lists"));
    assert!(read(lists_mail).await);
}

/// A message on [`Shelves`].
#[derive(Clone)]
struct Shelved {
    uid: u32,
    /// Names the message: its Message-ID and its subject.
    name: String,
    /// The name of the message it answers.
    answers: Option<&'static str>,
    flags: &'static str,
    /// The day of December it was sent.
    sent: u32,
}

/// The mod-sequence and the flags of each message of a folder by its UID.
type MailNumbers = BTreeMap<u32, (u64, &'static str)>;

/// What the test does while the server waits with an answer.
type Meanwhile = Box<dyn FnOnce() + Send>;

/// The folders of a server that other programs change between checks, each
/// with its UIDVALIDITY, its UIDNEXT and its mail.
#[derive(Default)]
struct Shelves {
    folders: Vec<(&'static str, u32, u32, Vec<Shelved>)>,
    /// Close the connection at a command that holds this, the first or a
    /// later one.
    cut_at: Option<(&'static str, usize)>,
    /// Turn down a command that holds this, the first or a later one.
    denied: Option<(&'static str, usize)>,
    /// Turn down every command that holds this.
    unknown: Option<&'static str>,
    /// Turn down opening this folder.
    refused: Option<&'static str>,
    /// What happens before the answer to a command that holds this.
    meanwhile: Option<(&'static str, Meanwhile)>,
    /// What another program changes before the answer to a command that
    /// holds this.
    elsewhere: Option<Elsewhere>,
    commands: Vec<String>,
    /// How long the text of the message with a UID is. The structure of one
    /// with 0 can't be read.
    texts: Option<fn(u32) -> usize>,
    numbers: Numbers,
    /// Each folder's mod-sequence, and that of each message by its UID, with
    /// the flags it stands for.
    numbered: HashMap<&'static str, (u64, MailNumbers)>,
    /// The highest mod-sequence of all.
    changes: u64,
}

/// Whether [`Shelves`] have CONDSTORE.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Numbers {
    #[default]
    None,
    Right,
    /// Only by name: every mailbox has 0.
    Zero,
    /// Changes don't raise them.
    Stuck,
    /// A change raises that of every folder.
    Shared,
}

impl Shelves {
    fn folder(&mut self, path: &str) -> &mut (&'static str, u32, u32, Vec<Shelved>) {
        self.folders
            .iter_mut()
            .find(|folder| folder.0 == path)
            .unwrap()
    }

    /// Changes the flags of a message.
    fn mark(&mut self, path: &str, name: &str, flags: &'static str) {
        let mail = &mut self.folder(path).3;
        let mail = mail.iter_mut().find(|mail| mail.name == name).unwrap();
        mail.flags = flags;
    }

    /// The folder's mod-sequence, which rises with any change to its mail.
    fn number(&mut self, path: &str) -> u64 {
        match self.numbers {
            Numbers::None => panic!("asked for a mod-sequence"),
            Numbers::Zero => return 0,
            _ => {}
        }
        let changes = &mut self.changes;
        let mut next = || {
            *changes = (*changes).max(1) + 1;
            *changes
        };
        for (path, _, _, mail) in &self.folders {
            let (highest, numbers) = self
                .numbered
                .entry(*path)
                .or_insert_with(|| (1, BTreeMap::new()));
            if self.numbers == Numbers::Stuck && *highest > 1 {
                continue;
            }
            let mail: BTreeMap<_, _> = mail.iter().map(|mail| (mail.uid, mail.flags)).collect();
            let before = numbers.len();
            numbers.retain(|uid, _| mail.contains_key(uid));
            if numbers.len() < before {
                *highest = next();
            }
            for (uid, flags) in mail {
                if numbers.get(&uid).is_none_or(|before| before.1 != flags) {
                    *highest = next();
                    numbers.insert(uid, (*highest, flags));
                }
            }
        }
        match self.numbers {
            Numbers::Shared => self.changes,
            _ => self.numbered[path].0,
        }
    }

    /// The folders whose flags or messages were compared since the last call.
    fn compared(&mut self) -> Vec<String> {
        let mut selected = String::new();
        let mut compared = Vec::new();
        for command in std::mem::take(&mut self.commands) {
            if let Some((_, path)) = command.split_once("SELECT ") {
                selected = path.trim().trim_matches('"').to_owned();
            } else if command.contains("SEARCH UNDELETED") || command.contains("(UID FLAGS)") {
                compared.push(selected.clone());
            }
        }
        compared.dedup();
        compared
    }

    fn put(&mut self, path: &str, name: &str, flags: &'static str) {
        let folder = self.folder(path);
        folder.3.push(Shelved {
            uid: folder.2,
            name: name.to_owned(),
            answers: None,
            flags,
            sent: 1,
        });
        folder.2 += 1;
    }

    fn put_answer(&mut self, path: &str, name: &str, answers: &'static str) {
        self.put(path, name, "");
        self.folder(path).3.last_mut().unwrap().answers = Some(answers);
    }

    /// Moves a message, which gets a new UID and keeps the rest.
    fn shift(&mut self, name: &str, from: &str, to: &str) {
        let source = &mut self.folder(from).3;
        let at = source.iter().position(|mail| mail.name == name).unwrap();
        let mut mail = source.remove(at);
        let target = self.folder(to);
        mail.uid = target.2;
        target.2 += 1;
        target.3.push(mail);
    }

    fn remove(&mut self, path: &str, name: &str) {
        self.folder(path).3.retain(|mail| mail.name != name);
    }

    /// The commands since the last call that hold one of `parts`, each as that.
    fn asked(&mut self, parts: &[&'static str]) -> Vec<&'static str> {
        std::mem::take(&mut self.commands)
            .iter()
            .filter_map(|command| parts.iter().copied().find(|part| command.contains(part)))
            .collect()
    }

    /// How often a FETCH asked for headers since the last call.
    fn header_fetches(&mut self) -> usize {
        std::mem::take(&mut self.commands)
            .iter()
            .filter(|command| command.contains("FETCH") && command.contains("HEADER.FIELDS"))
            .count()
    }

    fn answer(&mut self, command: &str, selected: &mut String) -> String {
        let fields: Vec<_> = command.split_whitespace().collect();
        let tag = fields[0];
        let in_set = |set: &str, uid: u32| {
            set.split(',').any(|range| {
                let (first, last) = range.split_once(':').unwrap_or((range, range));
                first.parse::<u32>().unwrap() <= uid
                    && (last == "*" || uid <= last.parse::<u32>().unwrap())
            })
        };
        if let Some((at, left)) = self.denied
            && command.contains(at)
        {
            self.denied = (left > 1).then_some((at, left - 1));
            if left == 1 {
                return format!("{tag} NO not now\r\n");
            }
        }
        if self
            .unknown
            .is_some_and(|unknown| command.contains(unknown))
        {
            return format!("{tag} BAD unknown\r\n");
        }
        match (fields[1], fields.get(2).copied()) {
            ("LOGIN", _) => format!("{tag} OK logged in\r\n"),
            ("CAPABILITY", _) => {
                let condstore = match self.numbers {
                    Numbers::None => "",
                    _ => " CONDSTORE",
                };
                format!(
                    "* CAPABILITY IMAP4rev1 LIST-STATUS MOVE UIDPLUS{condstore}\r\n\
                     {tag} OK capability\r\n"
                )
            }
            ("LIST", _) => {
                let mut reply = String::new();
                let mut numbers = HashMap::new();
                if command.contains("HIGHESTMODSEQ") {
                    let paths: Vec<_> = self.folders.iter().map(|folder| folder.0).collect();
                    for path in paths {
                        numbers.insert(path, format!(" HIGHESTMODSEQ {}", self.number(path)));
                    }
                }
                for (path, validity, next, mail) in &self.folders {
                    let number = numbers.get(path).map_or("", String::as_str);
                    let unseen = mail
                        .iter()
                        .filter(|mail| !mail.flags.contains("Seen"))
                        .count();
                    reply.push_str(&format!(
                        "* LIST () \"/\" {path}\r\n* STATUS {path} (MESSAGES {} UIDNEXT {next} \
                         UNSEEN {unseen} UIDVALIDITY {validity}{number})\r\n",
                        mail.len()
                    ));
                }
                format!("{reply}{tag} OK listed\r\n")
            }
            ("SELECT", Some(path)) => {
                let path = path.trim_matches('"').to_owned();
                if self.refused == Some(path.as_str()) {
                    return format!("{tag} NO not now\r\n");
                }
                let (_, validity, next, mail) = self.folder(&path);
                let reply = format!(
                    "* {} EXISTS\r\n* OK [UIDVALIDITY {validity}] valid\r\n\
                     * OK [UIDNEXT {next}] next\r\n{tag} OK [READ-WRITE] selected\r\n",
                    mail.len()
                );
                *selected = path;
                reply
            }
            ("UID", Some("SEARCH")) => {
                let set = if fields[3] == "UID" { fields[4] } else { "1:*" };
                let found: String = self
                    .folder(selected)
                    .3
                    .iter()
                    .filter(|mail| in_set(set, mail.uid))
                    .filter(|mail| {
                        !command.contains("UNDELETED") || !mail.flags.contains("Deleted")
                    })
                    .map(|mail| format!(" {}", mail.uid))
                    .collect();
                format!("* SEARCH{found}\r\n{tag} OK searched\r\n")
            }
            ("UID", Some("FETCH")) => {
                let date = chrono::Utc::now().format("%d-%b-%Y %H:%M:%S +0000");
                let mut reply = String::new();
                let since = command
                    .split_once("(CHANGEDSINCE ")
                    .map(|(_, since)| since.trim_end().trim_end_matches(')').parse::<u64>());
                let changed = since.map(|since| {
                    let since = since.unwrap();
                    self.number(selected);
                    let mut numbers = self.numbered[selected.as_str()].1.clone();
                    numbers.retain(|_, (number, _)| *number > since);
                    numbers
                });
                let texts = self.texts;
                for (index, mail) in self.folder(selected).3.iter().enumerate() {
                    if !in_set(fields[3], mail.uid) {
                        continue;
                    }
                    let mut number = String::new();
                    if let Some(changed) = &changed {
                        let Some((changed, _)) = changed.get(&mail.uid) else {
                            continue;
                        };
                        number = format!(" MODSEQ ({changed})");
                    }
                    let Shelved {
                        uid,
                        name,
                        answers,
                        flags,
                        sent,
                    } = mail;
                    let place = index + 1;
                    if command.contains("HEADER.FIELDS (MESSAGE-ID") {
                        let answers = answers
                            .map(|name| format!("In-Reply-To: <{name}@example.test>\r\n"))
                            .unwrap_or_default();
                        let header = format!(
                            "Message-ID: <{name}@example.test>\r\nFrom: sender@example.test\r\n\
                             {answers}To: reader@example.test\r\nSubject: {name}\r\n\
                             Date: {sent} Dec 2026 10:00:00 +0000\r\n\r\n"
                        );
                        reply.push_str(&format!(
                            "* {place} FETCH (UID {uid} FLAGS ({flags}) INTERNALDATE \"{date}\" \
                             RFC822.SIZE 200 BODY[HEADER.FIELDS (MESSAGE-ID FROM TO SUBJECT DATE)] \
                             {{{}}}\r\n{header})\r\n",
                            header.len()
                        ));
                    } else if command.contains("BODYSTRUCTURE") {
                        let structure = match texts.unwrap()(*uid) {
                            0 => "(\"TEXT\")".to_owned(),
                            size => format!(
                                "(\"TEXT\" \"PLAIN\" (\"CHARSET\" \"UTF-8\") NIL NIL \"7BIT\" {size} 1)"
                            ),
                        };
                        reply.push_str(&format!(
                            "* {place} FETCH (UID {uid} BODYSTRUCTURE {structure})\r\n"
                        ));
                    } else if command.contains("BODY.PEEK[TEXT]") {
                        let text = "a".repeat(texts.unwrap()(*uid));
                        // A message of one part comes with its content headers.
                        let header = "Content-Type: text/plain; charset=utf-8\r\n\r\n";
                        reply.push_str(&format!(
                            "* {place} FETCH (UID {uid} \
                             BODY[HEADER.FIELDS (CONTENT-TYPE CONTENT-TRANSFER-ENCODING)] {{{}}}\r\n\
                             {header} BODY[TEXT] {{{}}}\r\n{text})\r\n",
                            header.len(),
                            text.len(),
                        ));
                    } else {
                        reply.push_str(&format!(
                            "* {place} FETCH (UID {uid} FLAGS ({flags}){number})\r\n"
                        ));
                    }
                }
                format!("{reply}{tag} OK fetched\r\n")
            }
            // What the app marks as read, one message at a time.
            ("UID", Some("STORE")) if command.contains(" +FLAGS.SILENT (\\Seen)") => {
                let uid: u32 = fields[3].parse().unwrap();
                let mail = &mut self.folder(selected).3;
                mail.iter_mut().find(|mail| mail.uid == uid).unwrap().flags = "\\Seen";
                // What a session that asked for mod-sequences is told.
                let report = match self.numbers {
                    Numbers::None => String::new(),
                    _ => format!("* 1 FETCH (UID {uid} MODSEQ (900))\r\n"),
                };
                format!("{report}{tag} OK stored\r\n")
            }
            // The app's own moves, one message at a time.
            ("UID", Some("MOVE")) => {
                let uid: u32 = fields[3].parse().unwrap();
                let target = fields[4].trim_matches('"').to_owned();
                let name = self
                    .folder(selected)
                    .3
                    .iter()
                    .find(|mail| mail.uid == uid)
                    .unwrap()
                    .name
                    .clone();
                let source = selected.clone();
                self.shift(&name, &source, &target);
                let (_, validity, next, _) = self.folder(&target);
                format!(
                    "* OK [COPYUID {validity} {uid} {}] moved\r\n{tag} OK done\r\n",
                    *next - 1
                )
            }
            _ => panic!("unexpected command {command:?}"),
        }
    }
}

/// An account on a server with [`Shelves`], and the app's side of it.
struct ShelvedAccount {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    config: AccountConfig,
    shelves: Arc<Mutex<Shelves>>,
    baseline: Option<InboxBaseline>,
    session: Option<Session>,
    listing: FolderListing,
    cycle: u64,
    unsynced: std::collections::BTreeSet<String>,
}

impl ShelvedAccount {
    /// With an Inbox and `folders`, all empty.
    async fn new(folders: &[(&'static str, Option<&'static str>)]) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let shelves = Arc::new(Mutex::new(Shelves::default()));
        let served = shelves.clone();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let mut stream = BufReader::new(tls_acceptor().accept(tcp).await.unwrap());
                stream.write_all(b"* OK fixture ready\r\n").await.unwrap();
                let mut selected = String::new();
                loop {
                    let mut command = String::new();
                    if stream.read_line(&mut command).await.unwrap_or(0) == 0 {
                        break;
                    }
                    let reply = {
                        let mut shelves = served.lock().unwrap();
                        shelves.commands.push(command.clone());
                        if let Some((_, happen)) =
                            shelves.meanwhile.take_if(|(at, _)| command.contains(*at))
                        {
                            happen();
                        }
                        if let Some((_, change)) =
                            shelves.elsewhere.take_if(|(at, _)| command.contains(*at))
                        {
                            change(&mut shelves);
                        }
                        if let Some((at, left)) = shelves.cut_at
                            && command.contains(at)
                        {
                            shelves.cut_at = (left > 1).then_some((at, left - 1));
                            if left == 1 {
                                break;
                            }
                        }
                        shelves.answer(&command, &mut selected)
                    };
                    if stream.write_all(reply.as_bytes()).await.is_err() {
                        break;
                    }
                }
            }
        });
        let (dir, ctx, config, inbox) = deleted_mail_context(port).await;
        shelves
            .lock()
            .unwrap()
            .folders
            .push(("INBOX", 7, 1, Vec::new()));
        for &(path, role) in folders {
            shelves
                .lock()
                .unwrap()
                .folders
                .push((path, 7, 1, Vec::new()));
            let account_id = inbox.account_id;
            ctx.db
                .write(move |conn| {
                    let id = repo::folders::upsert(conn, account_id, path, Some("/"), role)?;
                    repo::folders::set_backfill(conn, id, Some(1), true)
                })
                .await
                .unwrap();
        }
        Self {
            _dir: dir,
            ctx,
            config,
            shelves,
            baseline: None,
            session: None,
            listing: listed_now(),
            cycle: 1,
            unsynced: Default::default(),
        }
    }

    fn server(&self) -> std::sync::MutexGuard<'_, Shelves> {
        self.shelves.lock().unwrap()
    }

    /// One check, with the follow-ups it asks for.
    async fn check(&mut self) -> Result<()> {
        let mut follow_up = false;
        for _ in 0..20 {
            if self.session.is_none() {
                let mut session = connect(&self.ctx, &self.config).await?;
                self.listing
                    .connected(imap::capabilities(&mut session).await?);
                self.session = Some(session);
            }
            let (hist_tx, _hist_rx) = mpsc::channel(1);
            let done = run_cycle(
                &self.ctx,
                &self.config,
                self.session.as_mut().unwrap(),
                &hist_tx,
                &mut self.baseline,
                &mut self.listing,
                CycleMode {
                    started: now_ms(),
                    cycle: self.cycle,
                    foreground_only: false,
                    immediate_follow_up: follow_up,
                    list_status: true,
                    inbox_pushed: PushedChanges::default(),
                    folders: FolderSync {
                        unsynced: self.unsynced.clone(),
                        checks: HashSet::new(),
                    },
                },
            )
            .await;
            match done {
                Ok(true) => follow_up = true,
                Ok(false) => {
                    // Never the fifth, which compares every folder in full.
                    self.cycle += if self.cycle % 5 == 4 { 2 } else { 1 };
                    return Ok(());
                }
                Err(error) => {
                    self.session = None;
                    return Err(error);
                }
            }
        }
        panic!("the check never ends");
    }

    /// What calls for another sync before the wait for new mail.
    async fn difference(&mut self) -> Option<Difference> {
        let inbox = self
            .ctx
            .db
            .read({
                let account_id = self.config.id;
                move |conn| repo::folders::by_role(conn, account_id, roles::INBOX)
            })
            .await
            .unwrap()
            .unwrap();
        let messages = self.baseline.and_then(|baseline| baseline.messages);
        let session = self.session.as_mut().unwrap();
        before_waiting(session, &inbox, messages, None)
            .await
            .unwrap()
            .0
    }

    /// The account downloads texts too, as `texts` says how long they are. It
    /// has the text of its first message already.
    async fn with_texts(texts: fn(u32) -> usize) -> Self {
        let mut account = Self::new(&[LISTS]).await;
        account.server().texts = Some(texts);
        account.server().put("INBOX", "first", "\\Seen");
        account.check().await.unwrap();
        account.check().await.unwrap();
        crate::db::testutil::store_settings(&account.ctx.db, &account.config).await;
        let first = account.ctx.db.write(|conn| {
            conn.execute("UPDATE messages SET body_state = 'cached'", [])?;
            Ok(())
        });
        first.await.unwrap();
        account.server().commands.clear();
        account
    }

    /// The names of the messages whose text came, in order.
    async fn read_offline(&self) -> Vec<String> {
        let texts = self.ctx.db.read(|conn| {
            let sql = "SELECT subject FROM messages WHERE body_state = 'cached'
                       AND subject <> 'first' ORDER BY uid";
            let mut stmt = conn.prepare(sql)?;
            let names = stmt.query_map([], |row| row.get(0))?;
            Ok(names.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        texts.await.unwrap()
    }

    /// Whether the end of the check wakes the background download.
    async fn text_waits(&self) -> bool {
        let id = self.config.id;
        let waits = self
            .ctx
            .db
            .read(move |conn| repo::messages::text_waits_since(conn, id, None));
        waits.await.unwrap()
    }

    /// Closes the app and starts it again.
    fn restart(&mut self) {
        self.session = None;
        self.baseline = None;
        self.listing = listed_now();
    }

    /// Each message the app has, as its folder, UID and name, in order.
    async fn shown(&self) -> Vec<(String, i64, String)> {
        self.ctx
            .db
            .read(|conn| {
                Ok(conn
                    .prepare(
                        "SELECT f.path, m.uid, m.subject FROM messages m
                         JOIN folders f ON f.id = m.folder_id
                         WHERE m.uid IS NOT NULL ORDER BY f.path, m.uid",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }

    /// The app has exactly what the server has in its synced folders, each
    /// message once, and counts the same mail as unread.
    async fn assert_in_step(&self) {
        let unread: i64 = self
            .server()
            .folders
            .iter()
            .filter(|(path, ..)| !self.unsynced.contains(*path))
            .flat_map(|(_, _, _, mail)| mail)
            .filter(|mail| !mail.flags.contains("Seen") && !mail.flags.contains("Draft"))
            .count() as i64;
        let counted: i64 = self
            .ctx
            .db
            .read(|conn| {
                Ok(conn.query_row(
                    "SELECT COALESCE(SUM(unread_count), 0) FROM threads",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(counted, unread);
        let mut expected: Vec<(String, i64, String)> = self
            .server()
            .folders
            .iter()
            .filter(|(path, ..)| !self.unsynced.contains(*path))
            .flat_map(|(path, _, _, mail)| {
                mail.iter()
                    .map(|mail| ((*path).to_owned(), i64::from(mail.uid), mail.name.clone()))
            })
            .collect();
        expected.sort();
        assert_eq!(self.shown().await, expected);
    }

    /// The ledger's rows, as id, UID, attempts and last change.
    async fn ledger(&self) -> Vec<(i64, i64, i64, i64)> {
        self.ctx
            .db
            .read(|conn| {
                Ok(conn
                    .prepare("SELECT id, uid, attempts, updated_at FROM sync_failures ORDER BY id")?
                    .query_map([], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?)
            })
            .await
            .unwrap()
    }

    /// The copies still to be fetched, as folder and UID.
    async fn wanted(&self) -> Vec<(i64, i64)> {
        let account_id = self.config.id;
        self.ctx
            .db
            .read(move |conn| repo::sync_failures::wanted_copies(conn, account_id))
            .await
            .unwrap()
    }

    async fn row(&self, name: &str) -> repo::messages::MessageRow {
        let (account_id, id) = (self.config.id, format!("{name}@example.test"));
        self.ctx
            .db
            .read(move |conn| Ok(repo::messages::by_message_id(conn, account_id, &id)?.unwrap()))
            .await
            .unwrap()
    }
}

/// The app takes the message out of the Inbox itself, after the Inbox's sync.
#[tokio::test]
async fn mail_the_app_moved_away_makes_no_difference_before_the_wait() {
    let mut account = ShelvedAccount::new(&[("Junk", Some(roles::SPAM))]).await;
    account.server().put("INBOX", "first", "");
    account.check().await.unwrap();
    assert_eq!(account.difference().await, None);

    account
        .ctx
        .db
        .write(|conn| repo::blocked::block(conn, "sender@example.test", 0))
        .await
        .unwrap();
    account.server().put("INBOX", "second", "");
    account.check().await.unwrap();
    assert_eq!(account.server().folder("INBOX").3.len(), 1);
    assert_eq!(account.difference().await, None);
}

/// The Inbox has older mail on the server than the app keeps.
#[tokio::test]
async fn older_mail_the_app_leaves_out_makes_no_difference_before_the_wait() {
    let mut account = ShelvedAccount::new(&[]).await;
    for name in ["first", "second", "third"] {
        account.server().put("INBOX", name, "");
    }
    let account_id = account.config.id;
    account
        .ctx
        .db
        .write(move |conn| {
            let inbox = repo::folders::by_role(conn, account_id, roles::INBOX)?.unwrap();
            repo::folders::set_last_seen_uid(conn, inbox.id, 2)?;
            repo::folders::set_backfill(conn, inbox.id, Some(3), true)
        })
        .await
        .unwrap();
    account.check().await.unwrap();
    let shown = account.shown().await;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].2, "third");
    assert_eq!(account.difference().await, None);

    account.server().remove("INBOX", "first");
    let difference = account.difference().await.unwrap();
    assert_eq!((difference.newest, difference.messages), (0, 2));
}

const TRASH: (&str, Option<&str>) = ("Trash", Some(roles::TRASH));
const LISTS: (&str, Option<&str>) = ("Lists", None);

/// Mail that another device moved back to the Inbox shows there with the
/// same check, as the server has it, and isn't announced.
#[tokio::test]
async fn mail_another_device_moved_back_shows_with_the_same_check() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    account.server().put("INBOX", "first", "\\Seen");
    account.server().put("Trash", "back", "");
    account.check().await.unwrap();
    account.assert_in_step().await;

    account.server().shift("back", "Trash", "INBOX");
    account.server().folder("INBOX").3[1].flags = "\\Seen \\Flagged";
    account.check().await.unwrap();
    account.assert_in_step().await;
    let after = account.row("back").await;
    assert!(after.is_read && after.is_starred);
    assert!(notified_messages(&account.ctx).await.is_empty());
}

/// What follows the writes to the store, such as the workers that download
/// older mail, rests through a check that finds nothing new. New mail wakes
/// it, and so does an account that has to sign in again or did.
#[tokio::test]
async fn a_check_without_news_leaves_what_follows_the_writes_at_rest() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    account.server().put("INBOX", "first", "\\Seen");
    account.check().await.unwrap();
    account.check().await.unwrap();
    let (ctx, id) = (account.ctx.clone(), account.config.id);
    let mut writes = ctx.db.writes();
    let mut events = ctx.bus.subscribe();

    set_state(&ctx, id, "syncing").await;
    account.check().await.unwrap();
    set_state(&ctx, id, "idle").await;
    assert!(!writes.has_changed().unwrap());
    let mut told = 0;
    while let Ok(event) = events.try_recv() {
        assert!(
            matches!(event, CoreEvent::AccountCaughtUp { .. }),
            "{event:?}"
        );
        told += 1;
    }
    assert_eq!(told, 1);

    account.server().put("INBOX", "second", "");
    account.check().await.unwrap();
    assert!(writes.has_changed().unwrap());
    for state in ["needs_reauth", "syncing"] {
        writes.mark_unchanged();
        set_state(&ctx, id, state).await;
        assert!(writes.has_changed().unwrap(), "{state}");
    }
    writes.mark_unchanged();
    set_state(&ctx, id, "idle").await;
    assert!(!writes.has_changed().unwrap());
}

/// The clock was an hour ahead when syncs last began to count. A complete
/// check counts for agents again, also one that finds nothing new.
#[tokio::test]
async fn a_check_without_news_counts_after_the_clock_was_set_back() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    account.server().put("INBOX", "first", "\\Seen");
    account.check().await.unwrap();
    account.check().await.unwrap();
    let (counts_from, id) = (account.ctx.sync_baseline.clone(), account.config.id);
    let ahead = now_ms() + 3_600_000;
    counts_from.set(id, ahead);
    account.check().await.unwrap();
    assert!(counts_from.of(id) < ahead);
}

/// The connection drops at each of the commands that bring new mail. No
/// count that the folder's mail isn't here for is stored, and the next check
/// brings everything.
#[tokio::test]
async fn a_check_that_was_cut_short_keeps_no_mail_from_the_next() {
    for command in ["LIST ", "SELECT ", "SEARCH ", "HEADER.FIELDS"] {
        for time in [1, 2] {
            let mut account = ShelvedAccount::new(&[LISTS]).await;
            account.server().put("INBOX", "first", "\\Seen");
            account.check().await.unwrap();
            account.check().await.unwrap();

            // A few come without a search.
            let more = if command == "SEARCH " {
                UNSEARCHED_MOST
            } else {
                0
            };
            for number in 0..=more {
                let mut server = account.server();
                server.put("INBOX", &format!("second{number}"), "");
                server.put("Lists", &format!("third{number}"), "");
            }
            account.server().cut_at = Some((command, time));
            let cut = account.check().await.is_err();
            assert!(cut || (command, time) == ("LIST ", 2), "{command} {time}");
            let account_id = account.config.id;
            let known = account.ctx.db.read(move |conn| {
                let folders = repo::folders::list(conn, Some(account_id))?;
                let known = repo::folders::server_statuses(conn, account_id)?;
                let count = |folder: Folder| (folder.path, known[&folder.id].messages);
                Ok(folders.into_iter().map(count).collect::<Vec<_>>())
            });
            let shown = account.shown().await;
            for (path, messages) in known.await.unwrap() {
                let here = shown.iter().filter(|(folder, ..)| *folder == path).count() as i64;
                assert!(messages.unwrap_or(0) <= here, "{command} {time} {path}");
            }

            account.server().cut_at = None;
            account.check().await.unwrap();
            account.assert_in_step().await;
        }
    }
}

/// The user files a message elsewhere while a check that finds nothing new
/// is under way. The same check moves it on the server.
#[tokio::test]
async fn mail_moved_here_during_a_check_goes_out_with_it() {
    for during in ["LIST ", "SELECT "] {
        let mut account = ShelvedAccount::new(&[LISTS]).await;
        account.server().put("INBOX", "first", "\\Seen");
        account.server().put("INBOX", "second", "\\Seen");
        account.check().await.unwrap();
        account.check().await.unwrap();

        let (db, account_id) = (account.ctx.db.clone(), account.config.id);
        let row = account.row("first").await;
        account.server().meanwhile = Some((
            during,
            Box::new(move || {
                meanwhile(&db, move |conn| {
                    let folders = repo::folders::list(conn, Some(account_id))?;
                    let folder = |path| folders.iter().find(|folder| folder.path == path).unwrap();
                    let (from, to) = (folder("INBOX").id, folder("Lists").id);
                    repo::messages::set_uid_and_folder(conn, row.id, to, None)?;
                    let payload = serde_json::json!({
                        "srcFolderId": from,
                        "srcUid": row.uid,
                        "targetFolderId": to,
                    });
                    repo::actions::enqueue(
                        conn,
                        account_id,
                        "move",
                        Some(row.id),
                        row.thread_id,
                        &payload,
                        None,
                    )?;
                    Ok(())
                });
            }),
        ));
        account.check().await.unwrap();
        assert_eq!(account.server().folder("Lists").3.len(), 1, "{during}");
        account.assert_in_step().await;
        account.check().await.unwrap();
        account.assert_in_step().await;
    }
}

/// Three messages leave the Inbox and come back under new UIDs, as after a
/// delete and Undo on a phone, once while the app watches and once while it
/// is closed. They stay, with their read state, star and label, and an
/// answer being written to one of them stays as well.
#[tokio::test]
async fn mail_deleted_and_taken_back_on_a_phone_stays() {
    for closed in [false, true] {
        let mut account = ShelvedAccount::new(&[TRASH]).await;
        let account_id = account.config.id;
        account
            .ctx
            .db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO labels (id, name, keyword, scope, owner_account_id)
                     VALUES (900, 'Work', 'work', 'account', ?1)",
                    [account_id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        for (name, flags) in [
            ("stays", ""),
            ("one", ""),
            ("two", "\\Seen \\Flagged work"),
            ("three", "\\Seen"),
        ] {
            account.server().put("INBOX", name, flags);
        }
        account.check().await.unwrap();
        let two = account.row("two").await;
        account
            .ctx
            .db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO messages (id, account_id, thread_id, message_id, subject, date, is_draft)
                     VALUES (901, ?1, ?2, 'answer@example.test', 'answer', 1, 1)",
                    rusqlite::params![account_id, two.thread_id],
                )?;
                conn.execute(
                    "INSERT INTO drafts_meta (message_id, mode, in_reply_to_message_id)
                     VALUES (901, 'reply', ?1)",
                    [two.id],
                )?;
                Ok(())
            })
            .await
            .unwrap();

        if closed {
            account.restart();
        }
        for name in ["one", "two", "three"] {
            account.server().shift(name, "INBOX", "Trash");
        }
        for name in ["one", "two", "three"] {
            account.server().shift(name, "Trash", "INBOX");
        }
        account.check().await.unwrap();
        account.assert_in_step().await;
        assert!(notified_messages(&account.ctx).await.is_empty());
        let one = account.row("one").await;
        assert!(!one.is_read && !one.is_starred);
        let two = account.row("two").await;
        assert!(two.is_read && two.is_starred);
        account
            .ctx
            .db
            .read(move |conn| {
                let kept: (i64, i64) = conn.query_row(
                    "SELECT (SELECT COUNT(*) FROM message_labels
                             WHERE message_id = ?1 AND label_id = 900),
                            (SELECT COUNT(*) FROM drafts_meta WHERE message_id = 901)",
                    [two.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                assert_eq!(kept, (1, 1));
                Ok(())
            })
            .await
            .unwrap();
    }
}

/// More mail than one step takes leaves the Inbox and comes back.
#[tokio::test]
async fn a_whole_inbox_taken_back_on_a_phone_stays() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    let names: Vec<String> = (0..450).map(|number| format!("mail-{number}")).collect();
    for name in &names {
        account.server().put("INBOX", name, "");
    }
    account.check().await.unwrap();
    for name in &names {
        account.server().shift(name, "INBOX", "Trash");
        account.server().shift(name, "Trash", "INBOX");
    }
    account.check().await.unwrap();
    account.assert_in_step().await;
    assert!(notified_messages(&account.ctx).await.is_empty());
}

/// A connection lost at any point of the check loses nothing: the next one
/// gets it right, also after a restart.
#[tokio::test]
async fn moved_mail_survives_a_lost_connection() {
    // The Inbox is opened and the message fetched twice: when the scan finds
    // it and once it left the other folder.
    for cut_at in [
        ("SELECT \"INBOX\"", 1),
        ("FETCH 2 ", 1),
        ("SELECT \"Trash\"", 1),
        ("SEARCH UNDELETED", 1),
        ("SELECT \"INBOX\"", 2),
        ("FETCH 2 ", 2),
    ] {
        for restart in [false, true] {
            let mut account = ShelvedAccount::new(&[TRASH]).await;
            account.server().put("INBOX", "first", "");
            account.server().put("Trash", "back", "");
            account.check().await.unwrap();
            account.server().shift("back", "Trash", "INBOX");
            account.server().cut_at = Some(cut_at);
            assert!(account.check().await.is_err(), "{cut_at:?}");
            if restart {
                account.restart();
            }
            account.check().await.unwrap();
            account.assert_in_step().await;
            assert!(notified_messages(&account.ctx).await.is_empty());
        }
    }
}

/// A connection lost while the Inbox is compared, after mail left it and
/// came back, leaves the comparison to the next check.
#[tokio::test]
async fn mail_taken_back_survives_a_lost_connection() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    for name in ["one", "two", "three"] {
        account.server().put("INBOX", name, "");
    }
    account.check().await.unwrap();
    for name in ["one", "two", "three"] {
        account.server().shift(name, "INBOX", "Trash");
        account.server().shift(name, "Trash", "INBOX");
    }
    account.server().cut_at = Some(("SEARCH UNDELETED", 1));
    assert!(account.check().await.is_err());
    account.check().await.unwrap();
    account.assert_in_step().await;
    assert!(notified_messages(&account.ctx).await.is_empty());
}

/// A message in two folders stays where the app shows it without being
/// fetched over and over, and shows in the other folder once it left the
/// first.
#[tokio::test]
async fn mail_in_two_folders_stays_put_until_one_lets_go() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().put("INBOX", "both", "");
    account.server().put("Lists", "both", "");
    account.check().await.unwrap();
    let shown = account.shown().await;
    assert_eq!(shown, [("INBOX".to_owned(), 1, "both".to_owned())]);
    account.server().header_fetches();
    let ledger = account.ledger().await;
    account.check().await.unwrap();
    let commands = std::mem::take(&mut account.server().commands);
    assert_eq!(commands.len(), 2, "a check at rest: {commands:?}");

    // Full checks among them.
    for cycle in 3..12 {
        account.cycle = cycle;
        account.check().await.unwrap();
        assert_eq!(account.shown().await, shown);
    }
    assert_eq!(account.server().header_fetches(), 0);
    assert_eq!(account.ledger().await, ledger);
    let status = status_for_account(&account.ctx.db, account.config.id)
        .await
        .unwrap();
    assert!(status.background.is_none_or(|work| work.failed == 0));

    account.cycle = 1;
    account.server().remove("INBOX", "both");
    account.check().await.unwrap();
    account.assert_in_step().await;

    // And gone from both, it goes.
    account.server().remove("Lists", "both");
    account.check().await.unwrap();
    assert!(account.shown().await.is_empty());
}

/// Two messages with one Message-ID, as some programs send, each come as
/// themselves, with their own date and text.
#[tokio::test]
async fn messages_with_one_message_id_come_as_themselves() {
    let mut account = ShelvedAccount::new(&[LISTS, ("More", None)]).await;
    account.server().put("INBOX", "report", "");
    account.server().put("Lists", "report", "\\Seen");
    account.server().folder("Lists").3[0].sent = 2;
    account.server().put("More", "report", "");
    account.check().await.unwrap();
    let id = account.row("report").await.id;
    let day = async |account: &ShelvedAccount| {
        let id = account.row("report").await.id;
        account
            .ctx
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT strftime('%d', date / 1000, 'unixepoch') FROM messages WHERE id = ?1",
                    [id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .unwrap()
    };
    assert_eq!(day(&account).await, "01");
    account
        .ctx
        .db
        .write(move |conn| repo::messages::set_body_state(conn, id, "cached"))
        .await
        .unwrap();

    account.server().remove("INBOX", "report");
    account.check().await.unwrap();
    assert_eq!(
        account.shown().await,
        [("Lists".to_owned(), 1, "report".to_owned())]
    );
    let row = account.row("report").await;
    assert_eq!(day(&account).await, "02");
    assert!(row.is_read);
    assert_eq!(row.body_state, "none");
    assert!(account.wanted().await.is_empty());
}

/// Two local messages with one Message-ID that both left their folders show
/// once, where the server still has a copy.
#[tokio::test]
async fn two_messages_with_one_message_id_that_left_show_once() {
    let mut account = ShelvedAccount::new(&[LISTS, TRASH]).await;
    account.server().put("INBOX", "twin", "");
    account.server().put("Lists", "twin", "");
    account.check().await.unwrap();
    account
        .ctx
        .db
        .write(|conn| {
            conn.execute(
                "INSERT INTO messages (account_id, thread_id, folder_id, uid, message_id,
                                       subject, date)
                 SELECT account_id, thread_id, (SELECT id FROM folders WHERE path = 'Lists'), 1,
                        message_id, subject, date FROM messages",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    account.server().remove("Lists", "twin");
    account.server().shift("twin", "INBOX", "Trash");
    account.check().await.unwrap();
    account.check().await.unwrap();
    account.assert_in_step().await;
    assert!(account.wanted().await.is_empty());
}

/// A message in two folders that another device deletes from both shows in
/// Trash alone, whether Trash is synced before the other folder or after it.
#[tokio::test]
async fn mail_deleted_from_two_folders_shows_in_trash() {
    for folders in [[LISTS, TRASH], [TRASH, LISTS]] {
        let mut account = ShelvedAccount::new(&folders).await;
        account.server().put("INBOX", "both", "");
        account.server().put("Lists", "both", "");
        account.check().await.unwrap();
        account.server().header_fetches();
        account.server().remove("Lists", "both");
        account.server().shift("both", "INBOX", "Trash");
        account.check().await.unwrap();
        account.assert_in_step().await;
        assert!(account.wanted().await.is_empty());
        assert_eq!(account.server().header_fetches(), 1);
    }
}

/// A copy in a folder left out of sync waits until the folder is synced
/// again, and keeps no other copy from showing.
#[tokio::test]
async fn moved_mail_shows_though_a_copy_is_in_a_folder_left_out() {
    let mut account = ShelvedAccount::new(&[LISTS, TRASH]).await;
    for name in ["trashed", "removed"] {
        account.server().put("INBOX", name, "");
        account.server().put("Lists", name, "");
    }
    account.check().await.unwrap();
    account.unsynced = ["Lists".to_owned()].into();
    account.server().shift("trashed", "INBOX", "Trash");
    account.server().remove("INBOX", "removed");
    account.check().await.unwrap();
    account.assert_in_step().await;

    account.unsynced.clear();
    account.check().await.unwrap();
    assert_eq!(
        account.shown().await,
        [
            ("Lists".to_owned(), 2, "removed".to_owned()),
            ("Trash".to_owned(), 1, "trashed".to_owned()),
        ]
    );
}

/// Moved mail in a folder the server won't open, or won't fetch it from,
/// comes with a later try.
#[tokio::test]
async fn moved_mail_waits_for_a_server_that_turns_it_down() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().put("INBOX", "both", "");
    account.server().put("Lists", "both", "");
    account.check().await.unwrap();
    account.server().refused = Some("Lists");
    account.server().remove("INBOX", "both");
    account.check().await.unwrap();
    assert_eq!(account.wanted().await.len(), 1);
    account.server().refused = None;
    account.check().await.unwrap();
    account.assert_in_step().await;

    account.server().put("INBOX", "other", "");
    account.server().put("Lists", "other", "");
    account.check().await.unwrap();
    account.server().remove("INBOX", "other");
    account.server().denied = Some(("FETCH 2 ", 1));
    account.check().await.unwrap();
    assert_eq!(
        header_failures(&account.ctx, account.config.id).await.len(),
        1
    );
    account
        .ctx
        .db
        .write(|conn| Ok(conn.execute("UPDATE sync_failures SET next_retry_at = 0", [])?))
        .await
        .unwrap();
    let mut session = account.session.take();
    retry_one_header_failure(&account.ctx, &account.config, &mut session)
        .await
        .unwrap();
    account.assert_in_step().await;
}

/// What the app itself has queued for a message comes before where the
/// server has it.
#[tokio::test]
async fn moved_mail_waits_for_queued_work() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    account.server().put("Trash", "back", "");
    account.check().await.unwrap();
    let row = account.row("back").await;
    let account_id = account.config.id;
    let action = account
        .ctx
        .db
        .write(move |conn| {
            repo::actions::enqueue(
                conn,
                account_id,
                "star",
                Some(row.id),
                row.thread_id,
                &serde_json::json!({}),
                Some(now_ms() + 600_000),
            )
        })
        .await
        .unwrap();
    account.server().shift("back", "Trash", "INBOX");
    account.check().await.unwrap();
    assert_eq!(account.row("back").await.folder_id, row.folder_id);

    account
        .ctx
        .db
        .write(move |conn| {
            conn.execute("DELETE FROM pending_actions WHERE id = ?1", [action])?;
            Ok(())
        })
        .await
        .unwrap();
    account.cycle = 5;
    account.check().await.unwrap();
    account.assert_in_step().await;
}

/// The folder a message is in besides gets new UIDs as the message leaves
/// the other: it comes with the folder's history.
#[tokio::test]
async fn moved_mail_comes_with_the_history_of_a_renumbered_folder() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().put("INBOX", "both", "");
    account.server().put("Lists", "both", "");
    account.check().await.unwrap();
    account.server().remove("INBOX", "both");
    account.server().folder("Lists").1 = 8;
    account.check().await.unwrap();
    assert!(account.wanted().await.is_empty());

    let account_id = account.config.id;
    let lists = account
        .ctx
        .db
        .read(move |conn| repo::folders::list(conn, Some(account_id)))
        .await
        .unwrap()
        .into_iter()
        .find(|folder| folder.path == "Lists")
        .unwrap();
    let session = account.session.as_mut().unwrap();
    imap::select(session, "Lists").await.unwrap();
    extend_history(&account.ctx, &account.config, session, &lists)
        .await
        .unwrap();
    account.assert_in_step().await;
}

/// A draft written anew on another device replaces the one here, though it
/// has the same Message-ID and size.
#[tokio::test]
async fn a_draft_edited_elsewhere_is_replaced() {
    let mut account = ShelvedAccount::new(&[("Drafts", Some(roles::DRAFTS))]).await;
    account.server().put("Drafts", "draft", "\\Draft");
    account.check().await.unwrap();
    let id = account.row("draft").await.id;
    account
        .ctx
        .db
        .write(move |conn| {
            conn.execute(
                "UPDATE messages SET internal_date = internal_date - 60000 WHERE id = ?1",
                [id],
            )?;
            repo::messages::set_body_state(conn, id, "cached")
        })
        .await
        .unwrap();
    account.server().put("Drafts", "draft", "\\Draft");
    account.server().folder("Drafts").3.remove(0);
    account.check().await.unwrap();
    account.assert_in_step().await;
    assert_eq!(account.row("draft").await.body_state, "none");
}

/// Mail deleted in the app goes to Trash on the server, and shows in the
/// Inbox again once another device put it back.
#[tokio::test]
async fn mail_deleted_here_and_put_back_elsewhere_shows() {
    let mut account = ShelvedAccount::new(&[TRASH]).await;
    account.server().put("INBOX", "back", "");
    account.check().await.unwrap();
    let row = account.row("back").await;
    let account_id = account.config.id;
    account
        .ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            let trash = repo::folders::by_role(&tx, account_id, roles::TRASH)?.unwrap();
            crate::enqueue_move(
                &tx,
                account_id,
                row.thread_id.unwrap(),
                row.id,
                row.folder_id,
                row.uid,
                trash.id,
                "trash",
                MailProtocol::Imap,
                false,
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    account.check().await.unwrap();
    assert_eq!(account.server().folder("Trash").3.len(), 1);
    account.assert_in_step().await;

    account.server().shift("back", "Trash", "INBOX");
    account.check().await.unwrap();
    account.assert_in_step().await;
    assert!(notified_messages(&account.ctx).await.is_empty());
}

/// A folder the server no longer has takes the copy in it along.
#[tokio::test]
async fn moved_mail_goes_with_the_folder_it_was_in() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().put("INBOX", "both", "");
    account.server().put("Lists", "both", "");
    account.check().await.unwrap();
    account.server().refused = Some("Lists");
    account.server().remove("INBOX", "both");
    account.check().await.unwrap();
    assert_eq!(account.wanted().await.len(), 1);

    account
        .server()
        .folders
        .retain(|folder| folder.0 != "Lists");
    let account_id = account.config.id;
    account
        .ctx
        .db
        .write(move |conn| {
            repo::folders::mark_missing_on_server(conn, account_id, &["INBOX".to_owned()].into())
        })
        .await
        .unwrap();
    account.check().await.unwrap();
    account.assert_in_step().await;
    assert!(account.wanted().await.is_empty());
}

/// Mail a rule filed stays there, and stays in the Inbox once another device
/// moved it back: the rule doesn't file it again.
#[tokio::test]
async fn a_rule_does_not_file_mail_again_that_was_moved_back() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    let account_id = account.config.id;
    account
        .ctx
        .db
        .write(move |conn| {
            let lists = repo::folders::upsert(conn, account_id, "Lists", Some("/"), None)?;
            repo::rules::save(
                conn,
                &MailRule {
                    id: 0,
                    account_id: Some(account_id),
                    name: "Lists".into(),
                    enabled: true,
                    match_all: true,
                    conditions: vec![RuleCondition {
                        field: RuleField::Subject,
                        header: String::new(),
                        op: RuleOp::Is,
                        value: "digest".into(),
                        negate: false,
                    }],
                    actions: vec![RuleAction::Move { folder: lists }],
                    stop: false,
                },
                0,
            )?;
            Ok(())
        })
        .await
        .unwrap();
    account.check().await.unwrap();
    account.server().put("INBOX", "digest", "");
    for _ in 0..3 {
        account.check().await.unwrap();
        assert_eq!(account.server().folder("Lists").3.len(), 1);
        account.assert_in_step().await;
    }

    account.server().shift("digest", "Lists", "INBOX");
    for _ in 0..3 {
        account.check().await.unwrap();
        assert_eq!(account.server().folder("INBOX").3.len(), 1);
        account.assert_in_step().await;
    }
    assert!(notified_messages(&account.ctx).await.is_empty());
}

/// Mail from a blocked sender stays out of the Inbox, also a second copy of
/// it after Spam was emptied elsewhere.
#[tokio::test]
async fn a_blocked_senders_other_copy_stays_out_of_the_inbox() {
    let mut account = ShelvedAccount::new(&[("Spam", Some(roles::SPAM))]).await;
    account
        .ctx
        .db
        .write(|conn| repo::blocked::block(conn, "sender@example.test", 0))
        .await
        .unwrap();
    account.check().await.unwrap();
    account.server().put("INBOX", "offer", "");
    account.server().put("INBOX", "offer", "");
    account.check().await.unwrap();
    assert_eq!(account.server().folder("Spam").3.len(), 1);
    let in_spam = [("Spam".to_owned(), 1, "offer".to_owned())];
    assert_eq!(account.shown().await, in_spam);
    // The next check takes in Spam's new count.
    account.check().await.unwrap();
    assert_eq!(account.shown().await, in_spam);

    account.server().remove("Spam", "offer");
    account.check().await.unwrap();
    account.check().await.unwrap();
    assert!(account.server().folder("INBOX").3.is_empty());
    account.assert_in_step().await;
    assert!(notified_messages(&account.ctx).await.is_empty());
}

/// Ignore the conversation of `name`.
async fn ignore(account: &ShelvedAccount, name: &str) {
    let thread_id = account.row(name).await.thread_id.unwrap();
    account
        .ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            assert!(crate::ignored_mail::ignore_thread(
                &tx,
                thread_id,
                &mut Default::default()
            )?);
            // The server hears of it in another test.
            tx.execute("DELETE FROM pending_actions", [])?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
}

/// Whether the next answer to `name`, in `path`, is quiet.
async fn is_quiet(account: &mut ShelvedAccount, path: &str, name: &'static str) -> bool {
    let answer = format!("answer-{}", now_ms());
    account.server().put_answer(path, &answer, name);
    account.check().await.unwrap();
    let row = account.row(&answer).await;
    let notified = notified_messages(&account.ctx).await.contains(&row.id);
    assert!(!(row.is_read && notified));
    row.is_read
}

/// A filter on the server can put a list's mail into a folder of its own.
#[tokio::test]
async fn ignored_mail_is_quiet_in_every_folder() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().put("INBOX", "plans", "\\Seen");
    account.server().put("Lists", "digest", "\\Seen");
    account.check().await.unwrap();
    for path in ["INBOX", "Lists"] {
        assert!(!is_quiet(&mut account, path, "plans").await, "{path}");
    }
    ignore(&account, "plans").await;
    for path in ["INBOX", "Lists"] {
        assert!(is_quiet(&mut account, path, "plans").await, "{path}");
        assert!(!is_quiet(&mut account, path, "digest").await, "{path}");
    }
}

/// The check that reads the flags in every folder again, which each fifth is.
async fn check_all(account: &mut ShelvedAccount) {
    account.cycle = 5;
    account.check().await.unwrap();
}

/// Each job wakes the store's thread and the account's worker, and a check
/// in full opens every folder. A few messages that are gone take no more.
#[tokio::test]
async fn a_check_in_full_takes_one_job_of_the_store_for_each_folder() {
    for gone in [0, 3] {
        let mut jobs = Vec::new();
        for folders in [&[LISTS][..], &[LISTS, TRASH, ("More", None)]] {
            let mut account = ShelvedAccount::new(folders).await;
            for (path, _) in folders {
                for name in 0..4 {
                    let name = format!("{name} in {path}");
                    account.server().put(path, &name, "\\Seen");
                }
            }
            account.check().await.unwrap();
            account.check().await.unwrap();
            account.assert_in_step().await;
            for (path, _) in folders {
                account.server().folder(path).3.truncate(4 - gone);
            }
            let before = account.ctx.db.jobs();
            check_all(&mut account).await;
            jobs.push(account.ctx.db.jobs() - before);
            account.assert_in_step().await;
        }
        assert_eq!(jobs[1] - jobs[0], 2, "{gone} gone: {jobs:?}");
    }
}

/// A folder another device emptied is empty here after the same check, though
/// that takes more than one job of the store, and the next has nothing to do.
#[tokio::test]
async fn a_check_finds_much_mail_gone_from_a_folder() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    for name in 0..450 {
        account
            .server()
            .put("Lists", &format!("digest-{name}"), "\\Seen");
    }
    account.server().put("INBOX", "plans", "\\Seen");
    for _ in 0..4 {
        account.check().await.unwrap();
    }
    account.assert_in_step().await;
    assert_eq!(account.shown().await.len(), 451);
    account.server().folder("Lists").3.clear();
    let mut events = account.ctx.bus.subscribe();
    check_all(&mut account).await;
    account.assert_in_step().await;
    assert_eq!(account.shown().await.len(), 1);
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let CoreEvent::MailUpdated { thread_ids } = event {
            told.push(thread_ids.len());
        }
    }
    assert_eq!(told, [200, 200, 50]);
    let before = account.ctx.db.jobs();
    check_all(&mut account).await;
    let once = account.ctx.db.jobs() - before;
    let before = account.ctx.db.jobs();
    check_all(&mut account).await;
    assert_eq!(account.ctx.db.jobs() - before, once);
}

/// Mail that comes to a folder while much of it is removed stays, though the
/// server didn't have it yet when that began.
#[tokio::test]
async fn mail_that_comes_while_much_is_removed_stays() {
    let account = ShelvedAccount::new(&[LISTS]).await;
    let (ctx, config) = (&account.ctx, &account.config);
    let account_id = config.id;
    let folder = ctx
        .db
        .read(move |conn| {
            let folders = repo::folders::list(conn, Some(account_id))?;
            Ok(folders.into_iter().find(|folder| folder.path == "Lists"))
        })
        .await
        .unwrap()
        .unwrap();
    let headers = (1..=450).map(|uid| deletion_header(uid, false)).collect();
    store_headers(ctx, config, &folder, headers, None, NewHeaders::Insert)
        .await
        .unwrap();
    account.server().folder("Lists").2 = 451;
    let mut session = connect(ctx, config).await.unwrap();
    imap::select(&mut session, "Lists").await.unwrap();
    let mut events = ctx.bus.subscribe();
    let comes = async {
        while !matches!(events.recv().await.unwrap(), CoreEvent::MailUpdated { .. }) {}
        account.server().put("Lists", "late", "");
        let late = vec![deletion_header(451, false)];
        store_headers(ctx, config, &folder, late, None, NewHeaders::Insert)
            .await
            .unwrap();
    };
    let removed = reconcile_mailbox(ctx, config, &mut session, &folder);
    let (removed, ()) = tokio::join!(removed, comes);
    removed.unwrap();
    assert_eq!(stored_uids(ctx, folder.id).await, [451]);
    let searches = account
        .server()
        .commands
        .iter()
        .filter(|command| command.contains("SEARCH UNDELETED"))
        .count();
    assert_eq!(searches, 2);
}

/// Each answer of a check in full that finds changes may be the one that
/// never comes.
#[tokio::test]
async fn a_check_in_full_that_was_cut_short_leaves_nothing_out() {
    for ((command, time), numbers) in [
        ("(UID FLAGS", 1),
        ("(UID FLAGS", 2),
        ("SEARCH UNDELETED", 1),
        ("SEARCH UNDELETED", 2),
    ]
    .into_iter()
    .flat_map(|at| [(at, Numbers::None), (at, Numbers::Right)])
    {
        let mut account = ShelvedAccount::new(&[LISTS]).await;
        account.server().numbers = numbers;
        for path in ["INBOX", "Lists"] {
            for name in ["stays", "goes"] {
                account.server().put(path, &format!("{name} in {path}"), "");
            }
        }
        account.check().await.unwrap();
        account.check().await.unwrap();
        check_all(&mut account).await;
        for path in ["INBOX", "Lists"] {
            account.server().folder(path).3[0].flags = "\\Seen";
            account.server().remove(path, &format!("goes in {path}"));
        }
        account.server().cut_at = Some((command, time));
        account.cycle = 5;
        assert!(
            account.check().await.is_err(),
            "{command} {time} {numbers:?}"
        );
        account.server().cut_at = None;
        // An ordinary check, which goes by the counts alone.
        account.cycle = 6;
        account.check().await.unwrap();
        account.assert_in_step().await;
    }
}

/// The user reads a message while the server is asked about their folder, and
/// files another, or an upload has the newest mail read again. The answers are
/// from before that, so where the newest mail or the folder itself changed,
/// the server is asked again.
#[tokio::test]
async fn what_changed_here_during_a_check_in_full_stays() {
    let filings = [(Some("second"), 1), (Some("third"), 2), (None, 2)];
    let runs = [Numbers::None, Numbers::Right]
        .into_iter()
        .flat_map(|numbers| filings.map(|(filed, asked)| (numbers, filed, asked)));
    for (numbers, filed, asked) in runs {
        let mut account = ShelvedAccount::new(&[LISTS]).await;
        account.server().numbers = numbers;
        for name in ["first", "second", "third"] {
            account.server().put("INBOX", name, "");
        }
        account.check().await.unwrap();
        account.check().await.unwrap();
        let (db, account_id) = (account.ctx.db.clone(), account.config.id);
        let read = account.row("first").await;
        let moved = match filed {
            Some(name) => Some(account.row(name).await),
            None => None,
        };
        account.server().commands.clear();
        account.server().meanwhile = Some((
            "SEARCH UNDELETED",
            Box::new(move || {
                meanwhile(&db, move |conn| {
                    let folders = repo::folders::list(conn, Some(account_id))?;
                    let folder = |path| folders.iter().find(|folder| folder.path == path).unwrap();
                    let (from, to) = (folder("INBOX").id, folder("Lists").id);
                    repo::messages::set_flags(conn, read.id, true, false)?;
                    repo::threads::recompute(conn, read.thread_id.unwrap())?;
                    let mut changes = vec![("mark_read", &read, serde_json::json!({}))];
                    if let Some(moved) = &moved {
                        repo::messages::set_uid_and_folder(conn, moved.id, to, None)?;
                        let payload = serde_json::json!({
                            "srcFolderId": from,
                            "srcUid": moved.uid,
                            "targetFolderId": to,
                        });
                        changes.push(("move", moved, payload));
                    } else {
                        repo::folders::lower_last_seen_uid(conn, from, 2)?;
                    }
                    for (kind, row, payload) in changes {
                        let (id, thread) = (Some(row.id), row.thread_id);
                        repo::actions::enqueue(conn, account_id, kind, id, thread, &payload, None)?;
                    }
                    Ok(())
                });
            }),
        ));
        check_all(&mut account).await;
        let commands = std::mem::take(&mut account.server().commands);
        let searches = commands
            .iter()
            .skip_while(|command| !command.contains("SEARCH UNDELETED"))
            .take_while(|command| !command.contains(" SELECT "))
            .filter(|command| command.contains("SEARCH UNDELETED"))
            .count();
        assert_eq!(searches, asked, "{numbers:?}, {filed:?}: {commands:?}");
        assert!(account.row("first").await.is_read);
        assert_eq!(account.server().folder("INBOX").3[0].flags, "\\Seen");
        let in_lists = account.server().folder("Lists").3.len();
        assert_eq!(in_lists, usize::from(filed.is_some()));
        account.check().await.unwrap();
        account.assert_in_step().await;
    }
}

/// A name or a command, and what another program does then.
type Elsewhere = (&'static str, fn(&mut Shelves));

const ELSEWHERE: [Elsewhere; 5] = [
    ("star", |server| {
        server.mark("Lists", "one", "\\Seen \\Flagged")
    }),
    ("label", |server| server.mark("Lists", "one", "\\Seen work")),
    // As many are unread as before.
    ("read", |server| {
        server.mark("Lists", "one", "");
        server.mark("Lists", "two", "\\Seen");
    }),
    ("replaced", |server| {
        server.remove("Lists", "one");
        server.put("Lists", "three", "\\Seen");
    }),
    // The new mail alone explains the counts.
    ("new mail", |server| {
        server.mark("Lists", "one", "\\Seen \\Flagged");
        server.put("Lists", "three", "");
    }),
];

/// An account whose folders were just compared with the server.
async fn compared_account(numbers: Numbers) -> ShelvedAccount {
    let mut account = ShelvedAccount::new(&[LISTS, ("More", None), ("Other", None)]).await;
    account.server().numbers = numbers;
    let account_id = account.config.id;
    account
        .ctx
        .db
        .write(move |conn| {
            conn.execute(
                "INSERT INTO labels (id, name, keyword, scope, owner_account_id)
                 VALUES (900, 'Work', 'work', 'account', ?1)",
                [account_id],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    account.server().put("INBOX", "first", "\\Seen");
    account.server().put("Lists", "one", "\\Seen");
    account.server().put("Lists", "two", "");
    account.server().put("More", "third", "\\Seen");
    account.server().put("Other", "fourth", "\\Seen");
    account.check().await.unwrap();
    account.check().await.unwrap();
    check_all(&mut account).await;
    account.assert_in_step().await;
    account.server().compared();
    account
}

/// The app has every message, with its read state, star and label.
async fn assert_same_flags(account: &ShelvedAccount, about: &str) {
    account.assert_in_step().await;
    let mail: Vec<(String, &str)> = account
        .server()
        .folders
        .iter()
        .flat_map(|folder| &folder.3)
        .map(|mail| (mail.name.clone(), mail.flags))
        .collect();
    for (name, flags) in mail {
        let row = account.row(&name).await;
        let id = row.id;
        let labelled = account.ctx.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM message_labels WHERE message_id = ?1 AND label_id = 900",
                [id],
                |row| row.get::<_, i64>(0),
            )?)
        });
        assert_eq!(
            (row.is_read, row.is_starred, labelled.await.unwrap() == 1),
            (
                flags.contains("Seen"),
                flags.contains("Flagged"),
                flags.contains("work")
            ),
            "{name}, {about}"
        );
    }
}

/// With mod-sequences, a change made elsewhere shows with the next check, and
/// a check in full opens only the folder it was made in. Without them, or
/// with a server that has none for its mailboxes or turns the question down,
/// the check in full opens every folder and finds it.
#[tokio::test]
async fn a_check_in_full_opens_the_folders_whose_number_changed() {
    let every = ["INBOX", "Lists", "More", "Other"];
    for (what, change) in ELSEWHERE {
        for (numbers, refused) in [
            (Numbers::Right, false),
            (Numbers::None, false),
            (Numbers::Zero, false),
            (Numbers::Right, true),
        ] {
            let about = format!("{what} {numbers:?} {refused}");
            let mut account = compared_account(numbers).await;
            if refused {
                // The rest of the session goes without.
                account.server().denied = Some(("HIGHESTMODSEQ", 1));
                account.check().await.unwrap();
                account.server().commands.clear();
            }
            let useful = numbers == Numbers::Right && !refused;

            check_all(&mut account).await;
            let asked = account
                .server()
                .commands
                .iter()
                .any(|command| command.contains("HIGHESTMODSEQ"));
            assert_eq!(asked, numbers != Numbers::None && !refused, "{about}");
            let compared = account.server().compared();
            assert_eq!(compared, if useful { &[] } else { &every[..] }, "{about}");

            change(&mut account.server());
            account.check().await.unwrap();
            if useful {
                let searched = account
                    .server()
                    .commands
                    .iter()
                    .any(|command| command.contains("SEARCH UNDELETED"));
                assert_eq!(searched, what == "replaced", "{about}");
                assert_eq!(account.server().compared(), ["Lists"], "{about}");
                assert_same_flags(&account, &about).await;
            }
            account.server().commands.clear();
            check_all(&mut account).await;
            assert_same_flags(&account, &about).await;
            let compared = account.server().compared();
            assert_eq!(compared, if useful { &[] } else { &every[..] }, "{about}");
        }
    }
}

/// Another change comes while the app compares the folder, or the connection
/// drops then. The number from before that isn't kept as if all was here.
#[tokio::test]
async fn a_number_never_stands_for_more_than_was_compared() {
    for at in ["SELECT \"Lists\"", "(UID FLAGS", "SEARCH UNDELETED"] {
        for cut in [false, true] {
            for full in [false, true] {
                let about = format!("{at} {cut} {full}");
                let mut account = compared_account(Numbers::Right).await;
                account.server().mark("Lists", "one", "\\Seen \\Flagged");
                account.server().remove("Lists", "two");
                if cut {
                    account.server().cut_at = Some((at, 1));
                } else {
                    account.server().elsewhere = Some((at, |server| {
                        server.mark("Lists", "one", "\\Seen work");
                    }));
                }
                account.cycle = if full { 5 } else { 6 };
                assert_eq!(account.check().await.is_err(), cut, "{about}");
                account.cycle = 6;
                account.check().await.unwrap();
                assert_same_flags(&account, &about).await;
                account.server().compared();
                check_all(&mut account).await;
                assert!(account.server().compared().is_empty(), "{about}");
            }
        }
    }
}

/// Another program marks a message as deleted and takes that back, or changes
/// one far below the newest. A server that has the numbers but can't tell
/// what changed since is asked for the recent flags.
#[tokio::test]
async fn the_changes_since_a_number_bring_all_that_another_program_did() {
    for unknown in [None, Some("CHANGEDSINCE")] {
        let mut account = compared_account(Numbers::Right).await;
        account.server().unknown = unknown;
        let about = format!("{unknown:?}");
        account.server().mark("Lists", "one", "\\Seen \\Deleted");
        account.check().await.unwrap();
        let shown = account.shown().await;
        assert!(!shown.iter().any(|(_, _, name)| name == "one"), "{about}");
        account.server().mark("Lists", "one", "\\Seen \\Flagged");
        account.check().await.unwrap();
        assert_same_flags(&account, &about).await;

        account.server().folder("Lists").2 = 5000;
        account.server().put("Lists", "newest", "\\Seen");
        account.check().await.unwrap();
        account.server().mark("Lists", "one", "\\Seen");
        account.check().await.unwrap();
        // Outside the window of the recent flags.
        assert_eq!(account.row("one").await.is_starred, unknown.is_some());
        account.server().compared();
        check_all(&mut account).await;
        assert!(account.server().compared().is_empty(), "{about}");
    }
}

/// Another program marks very many messages as read, most of them older than
/// what the app keeps. They are read and stored a batch at a time.
#[tokio::test]
async fn a_change_of_very_many_messages_comes_a_batch_at_a_time() {
    let mut account = compared_account(Numbers::Right).await;
    let older = 2 * FLAG_BATCH + 100;
    for number in 0..older {
        account.server().put("More", &format!("older {number}"), "");
    }
    account.server().put("More", "newest", "");
    let account_id = account.config.id;
    account
        .ctx
        .db
        .write(move |conn| {
            let folders = repo::folders::list(conn, Some(account_id))?;
            let more = folders.iter().find(|folder| folder.path == "More");
            let (id, newest) = (more.unwrap().id, older as i64 + 2);
            repo::folders::set_last_seen_uid(conn, id, newest - 1)?;
            repo::folders::set_backfill(conn, id, Some(newest), true)
        })
        .await
        .unwrap();
    account.check().await.unwrap();
    account.server().commands.clear();

    for mail in &mut account.server().folder("More").3 {
        mail.flags = "\\Seen \\Flagged";
    }
    account.check().await.unwrap();
    assert!(account.row("newest").await.is_starred);
    assert_eq!(account.server().compared(), ["More"]);
    check_all(&mut account).await;
    assert!(account.server().compared().is_empty());
}

/// A server that loses the connection at the question for the numbers is
/// asked twice, and then never again, so that mail still comes.
#[tokio::test]
async fn a_server_that_breaks_at_the_question_still_brings_mail() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().numbers = Numbers::Right;
    account.server().put("Lists", "one", "");
    for _ in 0..2 {
        account.server().cut_at = Some(("HIGHESTMODSEQ", 1));
        assert!(account.check().await.is_err());
    }
    account.server().cut_at = Some(("HIGHESTMODSEQ", 1));
    account.check().await.unwrap();
    account.assert_in_step().await;
}

/// Where every folder has the number of the account, any change raises all of
/// them. An ordinary check goes by the counts then, and a check in full by
/// the numbers.
#[tokio::test]
async fn one_number_for_all_folders_opens_none_in_an_ordinary_check() {
    let mut account = compared_account(Numbers::Shared).await;
    account.server().mark("Lists", "one", "\\Seen \\Flagged");
    account.check().await.unwrap();
    assert!(account.server().compared().is_empty());
    assert!(!account.row("one").await.is_starred);

    check_all(&mut account).await;
    assert_eq!(
        account.server().compared(),
        ["INBOX", "Lists", "More", "Other"]
    );
    assert_same_flags(&account, "shared").await;
    check_all(&mut account).await;
    assert!(account.server().compared().is_empty());
}

/// Every few hours all folders are compared, for a server whose numbers stand
/// although something changed.
#[tokio::test]
async fn a_server_that_counts_wrongly_is_compared_all_the_same() {
    let mut account = compared_account(Numbers::Stuck).await;
    account.server().mark("Lists", "one", "\\Seen \\Flagged");
    check_all(&mut account).await;
    assert!(!account.row("one").await.is_starred);

    let now = tokio::time::Instant::now();
    let compared_at = account.listing.compared_at.unwrap();
    assert!(!account.listing.compare_all_due(now));
    assert!(
        account
            .listing
            .compare_all_due(compared_at + COMPARE_ALL_INTERVAL)
    );
    account.listing.compared_at = None;
    check_all(&mut account).await;
    assert_same_flags(&account, "stuck").await;
    assert!(!account.listing.compare_all_due(now));
}

/// A mailbox made anew counts from the start, and can arrive at the number
/// that the one before it had.
#[test]
fn a_number_counts_only_with_the_uidvalidity_it_came_with() {
    let known = repo::folders::ServerStatus {
        uidvalidity: Some(7),
        uidnext: Some(51),
        messages: Some(50),
        unseen: Some(5),
        highestmodseq: Some(12),
    };
    let check = |uid_validity, mod_sequence| FolderCheck {
        reported: Some(imap::MailboxStatus {
            messages: 50,
            uid_next: Some(51),
            unseen: Some(5),
            uid_validity: Some(uid_validity),
            mod_sequence,
        }),
        known: Some(known),
        ..FolderCheck::default()
    };
    let pass = Pass {
        full: true,
        complete: false,
    };
    assert!(!check(7, Some(12)).opens(pass));
    assert_eq!(check(7, Some(12)).mod_sequence(false), Some(12));
    for other in [check(8, Some(12)), check(7, Some(13)), check(7, None)] {
        assert!(other.opens(pass));
        assert_eq!(other.mod_sequence(false), None);
    }
    assert!(check(7, None).unchanged() && !check(7, Some(13)).unchanged());
    // What changed since is asked for only where the number counts on.
    assert_eq!(check(7, Some(13)).since(), Some(12));
    assert_eq!(check(7, Some(13)).reconcile(0, 0, true), (true, false));
    for other in [check(8, Some(13)), check(7, Some(11))] {
        assert_eq!(other.since(), None);
        assert_eq!(other.reconcile(0, 0, true), (true, true));
    }
}

/// What another program does with `$muted` counts here, but not what merely
/// loses it.
#[tokio::test]
async fn muted_on_the_server_is_ignored_here_until_it_is_taken_off() {
    let mut account = ShelvedAccount::new(&[LISTS]).await;
    account.server().put("INBOX", "plans", "\\Seen");
    account.check().await.unwrap();
    account.server().folder("INBOX").3[0].flags = "\\Seen $Muted";
    check_all(&mut account).await;
    assert!(is_quiet(&mut account, "Lists", "plans").await);
    account.server().folder("INBOX").3[0].flags = "\\Seen";
    check_all(&mut account).await;
    assert!(!is_quiet(&mut account, "Lists", "plans").await);

    // Moved by a program that drops keywords.
    account.server().folder("INBOX").3[0].flags = "\\Seen $Muted";
    check_all(&mut account).await;
    account.server().folder("INBOX").3[0].flags = "\\Seen";
    account.server().shift("plans", "INBOX", "Lists");
    account.check().await.unwrap();
    check_all(&mut account).await;
    assert!(is_quiet(&mut account, "Lists", "plans").await);

    // Mail that had it before it came here was there when somebody ignored it.
    for path in ["INBOX", "Lists"] {
        let name = format!("muted in {path}");
        account.server().put(path, &name, "$Muted");
        account.check().await.unwrap();
        let row = account.row(&name).await;
        assert!(!row.is_read, "{path}");
        assert!(!notified_messages(&account.ctx).await.contains(&row.id));
    }
}

/// A rule that waits for the body announces the mail later, unless it is
/// ignored.
#[tokio::test]
async fn ignored_mail_that_stays_unread_is_not_announced_after_its_body_came() {
    use crate::models::{MailRule, RuleAction, RuleCondition, RuleField, RuleOp};
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let account_id = config.id;
    ctx.db
        .write(move |conn| {
            crate::db::testutil::share_account(conn, account_id);
            let condition = RuleCondition {
                field: RuleField::Body,
                header: String::new(),
                op: RuleOp::Contains,
                value: "invoice".into(),
                negate: false,
            };
            let rule = MailRule {
                id: 0,
                account_id: Some(account_id),
                name: "Invoices".into(),
                enabled: true,
                match_all: true,
                conditions: vec![condition],
                actions: vec![RuleAction::Star],
                stop: false,
            };
            repo::rules::save(conn, &rule, 0)?;
            Ok(())
        })
        .await
        .unwrap();
    let store = |header| {
        store_headers(
            &ctx,
            &config,
            &folder,
            vec![header],
            Some(1),
            NewHeaders::Arrived,
        )
    };
    let announced = |uid: i64| {
        let folder_id = folder.id;
        ctx.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT json_extract(rules_waiting, '$.announce') IS NOT NULL
                 FROM messages WHERE folder_id = ?1 AND uid = ?2",
                [folder_id, uid],
                |row| row.get::<_, bool>(0),
            )?)
        })
    };
    let (threads, _) = store(deletion_header(60, false)).await.unwrap();
    assert!(announced(60).await.unwrap());
    ctx.db
        .write(move |conn| {
            let tx = conn.transaction()?;
            crate::ignored_mail::ignore_thread(&tx, threads[0], &mut Default::default())?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    let mut reply = deletion_header(61, false);
    reply.header_bytes = b"Message-ID: <reply-61@example.test>\r\nFrom: sender@example.test\r\nIn-Reply-To: <deletion-60@example.test>\r\nSubject: Invoice\r\n\r\n".to_vec();
    store(reply).await.unwrap();
    assert!(!announced(61).await.unwrap());
}

/// `$muted` both ways over IMAP with a real server. Opt-in: it needs a
/// disposable account on loopback that has a folder "Lists" and takes
/// passwords without TLS, at FLECTAR_IMAP_TEST_PORT with
/// FLECTAR_CONTACTS_TEST_USER and FLECTAR_CONTACTS_TEST_PASSWORD.
#[tokio::test]
#[ignore = "needs a disposable IMAP account on loopback"]
async fn real_imap_server_keeps_ignored_conversations_muted() {
    let var = |name: &str| std::env::var(name).unwrap();
    let port = var("FLECTAR_IMAP_TEST_PORT").parse().unwrap();
    let password = var("FLECTAR_CONTACTS_TEST_PASSWORD");
    let (dir, ctx, mut config, _) = deleted_mail_context(port).await;
    config.username = var("FLECTAR_CONTACTS_TEST_USER");
    config.settings.connection.incoming_security = ConnectionSecurity::None;
    let store = ctx.credentials.clone();
    credentials::store_async(store, config.id, Slot::Password, password)
        .await
        .unwrap();
    let account_id = config.id;
    ctx.db
        .write(move |conn| {
            let id = repo::folders::upsert(conn, account_id, "Lists", Some("/"), None)?;
            repo::folders::set_backfill(conn, id, Some(1), true)
        })
        .await
        .unwrap();
    let mut other = connect(&ctx, &config).await.unwrap();
    let mut account = ShelvedAccount {
        _dir: dir,
        ctx,
        config,
        shelves: Default::default(),
        baseline: None,
        session: None,
        listing: listed_now(),
        cycle: 1,
        unsynced: Default::default(),
    };
    // Files mail with another program.
    async fn put(other: &mut Session, folder: &str, name: &str, answers: &str, seen: bool) {
        let raw = format!(
            "Message-ID: <{name}@example.test>\r\nReferences: {answers}\r\n\
             From: sam@example.test\r\nSubject: {name}\r\n\r\nHello\r\n"
        );
        imap::append(other, folder, raw.as_bytes(), seen)
            .await
            .unwrap();
    }
    async fn marks(other: &mut Session, folder: &str, uid: i64) -> [bool; 2] {
        imap::select(other, folder).await.unwrap();
        let flags = imap::fetch_flags(other, &uid.to_string()).await.unwrap();
        let (_, flags) = flags.first().expect("the message");
        let muted = |keyword: &String| keyword.eq_ignore_ascii_case("$muted");
        [flags.keywords.iter().any(muted), flags.seen]
    }

    put(&mut other, "INBOX", "plans", "", true).await;
    account.check().await.unwrap();
    let plans = account.row("plans").await;
    let thread_id = plans.thread_id.unwrap();
    account
        .ctx
        .db
        .write(move |conn| {
            let tx = conn.transaction()?;
            crate::ignored_mail::ignore_thread(&tx, thread_id, &mut Default::default())?;
            tx.commit()?;
            Ok(())
        })
        .await
        .unwrap();
    account.check().await.unwrap();
    let uid = plans.uid.unwrap();
    assert_eq!(marks(&mut other, "INBOX", uid).await, [true, true]);

    // An answer in another folder, under a new subject.
    put(&mut other, "Lists", "one", "<plans@example.test>", false).await;
    account.check().await.unwrap();
    account.check().await.unwrap();
    let one = account.row("one").await;
    assert!(one.is_read && !notified_messages(&account.ctx).await.contains(&one.id));
    let one = one.uid.unwrap();
    assert_eq!(marks(&mut other, "Lists", one).await, [true, true]);

    // Another program takes it off everywhere, and the next one is heard.
    for (folder, uid) in [("INBOX", uid), ("Lists", one)] {
        imap::select(&mut other, folder).await.unwrap();
        let uid = uid.try_into().unwrap();
        imap::store_flag(&mut other, uid, "$muted", false)
            .await
            .unwrap();
    }
    check_all(&mut account).await;
    put(&mut other, "Lists", "two", "<one@example.test>", false).await;
    account.check().await.unwrap();
    assert!(!account.row("two").await.is_read);
}

const POLISH: &str = "Dzień dobry, przesyłam zaległą fakturę za styczeń. Proszę o potwierdzenie, \
                      że wszystko się zgadza, i życzę miłego dnia.";
const POLISH_SUBJECT: &str = "Zaległa płatność";

/// The header of a message, whose sender and subject are in Windows-1250
/// without saying so, and its plan with a text that names `charset`.
fn polish_header(charset: Option<&str>) -> FetchedHeader {
    let raw = |text: &str| encoding_rs::WINDOWS_1250.encode(text).0.into_owned();
    FetchedHeader {
        header_bytes: [
            b"Message-ID: <bill@example.test>\r\nFrom: ".as_slice(),
            &raw("Łucja"),
            b" <lucja@example.test>\r\nTo: reader@example.test\r\nSubject: ",
            &raw(POLISH_SUBJECT),
            b"\r\n\r\n",
        ]
        .concat(),
        mime_plan: Some(crate::mime::MimePlan {
            text_sections: vec![crate::mime::PlannedTextSection {
                section: "1".into(),
                kind: crate::mime::TextSectionKind::Plain,
                mime_type: "text/plain".into(),
                transfer_encoding: "8bit".into(),
                charset: charset.map(str::to_owned),
                size: 200,
                message: None,
                whole_body: false,
            }],
            ..Default::default()
        }),
        ..deletion_header(7, false)
    }
}

/// Store the header of a Polish message that names `charset` as IMAP lists
/// it, and then its text as IMAP hands it over. Returns its subject, its
/// sender, and its text.
async fn polish_message(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder: &Folder,
    charset: Option<&str>,
) -> crate::models::MessageDetail {
    let text = encoding_rs::WINDOWS_1250.encode(POLISH).0;
    stored_as_imap_does(ctx, config, folder, polish_header(charset), &text).await
}

/// Store `header` as IMAP lists it, and then its text, `text` as its plan
/// names it.
async fn stored_as_imap_does(
    ctx: &SyncCtx,
    config: &AccountConfig,
    folder: &Folder,
    header: FetchedHeader,
    text: &[u8],
) -> crate::models::MessageDetail {
    let plan = header.mime_plan.clone().unwrap();
    let named = plan.text_sections[0].charset.clone();
    store_headers(ctx, config, folder, vec![header], None, NewHeaders::Insert)
        .await
        .unwrap();
    let folder_id = folder.id;
    let message_id = ctx
        .db
        .write(move |conn| {
            let id = repo::messages::by_folder_uid(conn, folder_id, 7)?
                .unwrap()
                .id;
            conn.execute(
                "UPDATE messages SET body_state = 'fetching' WHERE id = ?1",
                [id],
            )?;
            Ok(id)
        })
        .await
        .unwrap();
    let named = named.map_or(String::new(), |charset| format!("; charset={charset}"));
    let content = decode_selective_content(
        PlannedBodyFetch {
            message_id,
            uid: 7,
            plan,
            country: Some("pl".into()),
        },
        vec![imap::FetchedSection {
            section: "1".into(),
            mime_header: format!("Content-Type: text/plain{named}\r\n\r\n").into_bytes(),
            body: text.to_vec(),
        }],
    )
    .unwrap();
    persist_selective_batch(
        ctx,
        config.id,
        SelectivePersistGuard::Priority { folder_id },
        vec![content],
        None,
    )
    .await
    .unwrap();
    ctx.db
        .read(move |conn| repo::messages::detail(conn, message_id))
        .await
        .unwrap()
}

/// The header comes before the text, which says what encoding both are in
/// (#883).
#[tokio::test]
async fn a_raw_sender_and_subject_read_as_the_text_that_comes_later() {
    for charset in [None, Some("windows-1250")] {
        let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
        let shown = polish_message(&ctx, &config, &folder, charset).await;
        assert_eq!(shown.subject, POLISH_SUBJECT, "{charset:?}");
        assert_eq!(shown.from.name.as_deref(), Some("Łucja"), "{charset:?}");
        assert_eq!(shown.text_body.as_deref().map(str::trim), Some(POLISH));
        assert_eq!(shown.text_repair, crate::models::TextRepair::None);
    }
}

/// The sender is learned with the header, before the text says how to read
/// the name.
#[tokio::test]
async fn a_learned_contact_takes_the_name_its_message_turns_out_to_have() {
    for (learned, expected) in [("guessed", "Łucja"), ("Lucy", "Lucy")] {
        let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
        let shown = polish_message(&ctx, &config, &folder, None).await;
        let id = shown.id;
        let contact = ctx
            .db
            .write(move |conn| {
                // As the header alone was read.
                conn.execute(
                    "UPDATE messages SET from_name = 'guessed' WHERE id = ?1",
                    [id],
                )?;
                conn.execute("DELETE FROM contacts", [])?;
                conn.execute(
                    "INSERT INTO contacts (email, name, folded)
                     VALUES ('lucja@example.test', ?1, 'guessed lucja@example.test')",
                    [learned],
                )?;
                let header = polish_header(None).header_bytes;
                let encoding = crate::mime::TextEncoding::named("windows-1250");
                let headers = crate::mime::parse_header_block_with(&header, encoding.as_ref())?;
                repo::text_readings::store_header(conn, id, &headers)?;
                Ok(
                    conn.query_row("SELECT name, folded FROM contacts", [], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?,
                )
            })
            .await
            .unwrap();
        assert_eq!(contact.0, expected);
        assert_eq!(contact.1.starts_with("guessed"), expected != "Łucja");
    }
}

/// Text in plain letters says nothing about a subject that names the wrong
/// encoding, and one that names the right one has nothing to repair.
#[tokio::test]
async fn a_wrong_subject_over_a_plain_text_offers_a_repair() {
    use crate::models::TextRepair;
    use base64::Engine;
    let subject = encoding_rs::WINDOWS_1250.encode(POLISH_SUBJECT).0;
    let subject = base64::engine::general_purpose::STANDARD.encode(subject);
    for (name, text_repair) in [
        ("iso-8859-1", TextRepair::Offered),
        ("windows-1250", TextRepair::None),
    ] {
        for charset in [None, Some("us-ascii"), Some("iso-8859-1")] {
            let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
            let header = FetchedHeader {
                header_bytes: format!(
                    "Message-ID: <bill@example.test>\r\nFrom: Ana <ana@example.pl>\r\n\
                     Subject: =?{name}?B?{subject}?=\r\n\r\n"
                )
                .into_bytes(),
                ..polish_header(charset)
            };
            let shown = stored_as_imap_does(&ctx, &config, &folder, header, b"Hello Ana").await;
            assert_eq!(
                shown.subject == POLISH_SUBJECT,
                name == "windows-1250",
                "{name}"
            );
            assert_eq!(shown.text_repair, text_repair, "{name} over {charset:?}");
        }
    }
}

/// A message whose encoding was repaired reads so when the server lists it
/// anew, as after a move or when its folder is read from the start.
#[tokio::test]
async fn a_repaired_message_stays_repaired_when_it_is_listed_anew() {
    use crate::models::TextRepair;
    let (_dir, ctx, config, folder) = deleted_mail_context(1).await;
    let shown = polish_message(&ctx, &config, &folder, Some("iso-8859-1")).await;
    assert_eq!(shown.text_repair, TextRepair::Offered);
    assert_ne!(shown.text_body.as_deref().map(str::trim), Some(POLISH));
    let id = shown.id;
    ctx.db
        .write(move |conn| {
            repo::text_readings::set_repaired(conn, id, true)?;
            conn.execute("DELETE FROM messages WHERE id = ?1", [id])?;
            Ok(())
        })
        .await
        .unwrap();

    let again = polish_message(&ctx, &config, &folder, Some("iso-8859-1")).await;
    assert_eq!(again.text_repair, TextRepair::Repaired);
    assert_eq!(again.subject, POLISH_SUBJECT);
    assert_eq!(again.from.name.as_deref(), Some("Łucja"));
    assert_eq!(again.text_body.as_deref().map(str::trim), Some(POLISH));
}

/// Plans in the folder Trips, as UID 5, moved to Projects and from there to
/// Later here. The server heard of neither move. Returns the three folders,
/// Plans and the moves.
async fn moved_twice(ctx: &SyncCtx, account_id: i64) -> ([Folder; 3], i64, [i64; 2]) {
    let write = ctx.db.write(move |conn| {
        let folder = |path| {
            let id = repo::folders::upsert(conn, account_id, path, Some("/"), None)?;
            Ok::<_, CoreError>(repo::folders::get(conn, id)?.unwrap())
        };
        let folders = [folder("Trips")?, folder("Projects")?, folder("Later")?];
        let thread_id = repo::threads::create(conn, account_id, None, "plans")?;
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, message_id, subject,
               from_addr, date, is_read, is_starred)
             VALUES (?1, ?2, ?3, 'deletion-5@example.test', 'Message 5',
               'sender@example.test', 1000, 1, 1)",
            rusqlite::params![thread_id, account_id, folders[2].id],
        )?;
        let message_id = conn.last_insert_rowid();
        let queue = |from: usize, uid: Option<i64>| {
            let payload = serde_json::json!({
                "srcFolderId": folders[from].id, "srcUid": uid,
                "targetFolderId": folders[from + 1].id,
            });
            let (message, thread) = (Some(message_id), Some(thread_id));
            repo::actions::enqueue(conn, account_id, "move", message, thread, &payload, None)
        };
        let moves = [queue(0, Some(5))?, queue(1, None)?];
        Ok((folders, message_id, moves))
    });
    write.await.unwrap()
}

/// The server refuses the move `id` for good.
async fn refused(ctx: &SyncCtx, id: i64) {
    let write = ctx.db.write(move |conn| {
        let action = repo::actions::get(conn, id)?.unwrap();
        crate::queue::rollback_failed_for_tests(conn, &action, "refused");
        Ok(())
    });
    write.await.unwrap();
}

/// A sync finds the mail of [`moved_twice`] in `folder`.
async fn found_in(ctx: &SyncCtx, config: &AccountConfig, folder: &Folder) {
    let found = vec![deletion_header(5, false)];
    store_headers(ctx, config, folder, found, None, NewHeaders::Insert)
        .await
        .unwrap();
}

/// The messages here: each with its folder and UID, and whether it is read
/// and starred.
async fn messages_here(ctx: &SyncCtx) -> Vec<(i64, i64, Option<i64>, bool, bool)> {
    let read = ctx.db.read(|conn| {
        let mut mail =
            conn.prepare("SELECT id, folder_id, uid, is_read, is_starred FROM messages")?;
        let mail = mail.query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
        Ok(mail.collect::<rusqlite::Result<_>>()?)
    });
    read.await.unwrap()
}

/// A sync finds mail in the folder that a refused move was to take it out of,
/// before the move after that one fails too, or after. It stays one message
/// either way, with what was done to it here.
#[tokio::test]
async fn mail_found_between_two_failed_moves_stays_one_message() {
    for found_between in [true, false] {
        let (_dir, ctx, config, _) = deleted_mail_context(1).await;
        let account_id = config.id;
        let ([trips, ..], message_id, moves) = moved_twice(&ctx, account_id).await;
        let marked = ctx.db.write(move |conn| {
            for mark in ["mark_read", "star"] {
                let (message, nothing) = (Some(message_id), serde_json::json!({}));
                repo::actions::enqueue(conn, account_id, mark, message, None, &nothing, None)?;
            }
            Ok(())
        });
        marked.await.unwrap();
        refused(&ctx, moves[0]).await;
        if found_between {
            found_in(&ctx, &config, &trips).await;
        }
        refused(&ctx, moves[1]).await;
        found_in(&ctx, &config, &trips).await;
        assert_eq!(
            messages_here(&ctx).await,
            [(message_id, trips.id, Some(5), true, true)],
            "found between: {found_between}"
        );
    }
}

/// Another device renames the folder that refused moves were to take mail out
/// of. The mail isn't put into the old one, which is hidden. It is shown where
/// the first move took it, until the next sync finds it in the renamed one.
#[tokio::test]
async fn mail_of_refused_moves_is_found_in_the_renamed_folder() {
    for moves_refused in [1, 2] {
        let (_dir, ctx, config, _) = deleted_mail_context(1).await;
        let account_id = config.id;
        let (folders, message_id, moves) = moved_twice(&ctx, account_id).await;
        let shown = folders[1].id;
        let renamed = ctx.db.write(move |conn| {
            if moves_refused == 1 {
                conn.execute("DELETE FROM pending_actions WHERE id = ?1", [moves[1]])?;
                conn.execute("UPDATE messages SET folder_id = ?1", [shown])?;
            }
            let id = repo::folders::upsert(conn, account_id, "Journeys", Some("/"), None)?;
            let listed = ["INBOX", "Projects", "Later", "Journeys"].map(str::to_owned);
            repo::folders::mark_missing_on_server(conn, account_id, &listed.into())?;
            Ok(repo::folders::get(conn, id)?.unwrap())
        });
        let renamed = renamed.await.unwrap();
        for id in &moves[..moves_refused] {
            refused(&ctx, *id).await;
        }
        let [(id, folder, uid, ..)] = messages_here(&ctx).await[..] else {
            panic!("one message");
        };
        assert_eq!((id, folder, uid), (message_id, shown, None));
        found_in(&ctx, &config, &renamed).await;
        let [(id, folder, uid, ..)] = messages_here(&ctx).await[..] else {
            panic!("one message");
        };
        assert_eq!((id, folder, uid), (message_id, renamed.id, Some(5)));
    }
}

/// The folder that mail is on its way to is gone from an IMAP server. The mail
/// is shown where the server has it, with the marks that wait. A move the
/// server may have made leaves that to the next sync, and one out of the folder
/// takes the mail from where it is.
#[tokio::test]
async fn mail_on_its_way_to_a_missing_folder_is_back_where_it_was() {
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Case {
        Waits,
        FirstRefused,
        Tried,
        MovedOn,
    }
    for case in [Case::Waits, Case::FirstRefused, Case::Tried, Case::MovedOn] {
        let (_dir, ctx, config, _) = deleted_mail_context(1).await;
        let account_id = config.id;
        let ([trips, _, later], message_id, moves) = moved_twice(&ctx, account_id).await;
        if case == Case::FirstRefused {
            refused(&ctx, moves[0]).await;
        }
        let listed: &[&str] = match case {
            Case::MovedOn => &["INBOX", "Trips", "Later"],
            _ => &["INBOX", "Trips", "Projects"],
        };
        let listed = listed.iter().map(|path| path.to_string()).collect();
        let gone = ctx.db.write(move |conn| {
            if case == Case::Tried {
                repo::actions::note_may_have_run(conn, moves[0])?;
            }
            let star = serde_json::json!({});
            let star = repo::actions::enqueue(
                conn,
                account_id,
                "star",
                Some(message_id),
                None,
                &star,
                None,
            )?;
            repo::folders::mark_missing_on_server(conn, account_id, &listed)?;
            let action = |id| Ok::<_, CoreError>(repo::actions::get(conn, id)?.unwrap());
            Ok((action(moves[0])?, action(moves[1])?, action(star)?))
        });
        let (first, second, star) = gone.await.unwrap();
        assert_eq!(star.state, "pending", "{case:?}");
        let shown = match case {
            Case::Waits | Case::FirstRefused => (trips.id, Some(5)),
            Case::Tried => (trips.id, None),
            Case::MovedOn => (later.id, None),
        };
        let mail = messages_here(&ctx).await;
        assert_eq!(
            mail,
            [(message_id, shown.0, shown.1, true, true)],
            "{case:?}"
        );
        if case == Case::MovedOn {
            assert_eq!([first.state, second.state], ["cancelled", "pending"]);
            assert_eq!(second.payload["srcFolderId"], trips.id);
            assert_eq!(second.payload["srcUid"], 5);
            continue;
        }
        assert_eq!(second.state, "cancelled", "{case:?}");
        found_in(&ctx, &config, &trips).await;
        assert_eq!(
            messages_here(&ctx).await,
            [(message_id, trips.id, Some(5), true, true)],
            "{case:?}"
        );
    }
}

/// What a check asks for to bring the texts of new mail.
const TEXTS: [&str; 4] = [
    "LOGIN",
    "HEADER.FIELDS (MESSAGE-ID",
    "BODYSTRUCTURE",
    "BODY.PEEK[TEXT]",
];

/// The texts of a few new messages come over the connection that brought their
/// headers, once those are shown. Nothing is left for another connection.
#[tokio::test]
async fn the_texts_of_a_few_new_messages_come_with_their_headers() {
    let mut account = ShelvedAccount::with_texts(|_| 40).await;
    account.server().put("INBOX", "second", "");
    account.server().put("INBOX", "third", "");
    account.server().put("Lists", "fourth", "");
    let mut events = account.ctx.bus.subscribe();
    let (told, first) = std::sync::mpsc::channel();
    account.server().meanwhile = Some((
        "BODYSTRUCTURE",
        Box::new(move || {
            let mut shown = false;
            while let Ok(event) = events.try_recv() {
                shown |= matches!(event, CoreEvent::MailUpdated { .. });
            }
            told.send(shown).unwrap();
        }),
    ));
    account.check().await.unwrap();
    let one_folder = &TEXTS[1..4];
    assert_eq!(
        account.server().asked(&TEXTS),
        [one_folder, one_folder].concat()
    );
    assert!(first.recv().unwrap(), "shown before the text");
    let read = account.read_offline().await;
    assert_eq!(read.len(), 3, "{read:?}");
    assert!(!account.text_waits().await);
}

/// More than a few texts, or large ones, are left to the background download,
/// and so are all of them if the account wants headers only.
#[tokio::test]
async fn many_or_large_texts_are_left_to_the_background_download() {
    let arrive = async |account: &mut ShelvedAccount, count: u32| {
        for _ in 0..count {
            let name = format!("mail{}", account.server().folder("INBOX").2);
            account.server().put("INBOX", &name, "");
        }
        account.check().await.unwrap();
        account.server().asked(&TEXTS[2..])
    };
    let mut account = ShelvedAccount::with_texts(|_| 40).await;
    assert_eq!(arrive(&mut account, 11).await, [""; 0]);
    assert!(account.text_waits().await);
    assert_eq!(arrive(&mut account, 10).await, TEXTS[2..4]);

    let mut account = ShelvedAccount::with_texts(|_| 130 * 1024).await;
    assert_eq!(arrive(&mut account, 1).await, TEXTS[2..3]);
    assert!(account.text_waits().await);

    // A newsletter comes by itself, also beside small ones.
    let mut account = ShelvedAccount::with_texts(|_| 100 * 1024).await;
    assert_eq!(arrive(&mut account, 1).await, TEXTS[2..4]);
    assert!(!account.text_waits().await);
    let one_large = |uid| if uid == 4 { 100 * 1024 } else { 40 };
    let mut account = ShelvedAccount::with_texts(one_large).await;
    let asked = arrive(&mut account, 6).await;
    assert_eq!(asked, [TEXTS[2], TEXTS[3], TEXTS[3]]);
    assert!(!account.text_waits().await);

    // The newest go first, one for each command and 256 KB together.
    let mut account = ShelvedAccount::with_texts(|_| 60 * 1024).await;
    let asked = arrive(&mut account, 6).await;
    assert_eq!(asked[0], TEXTS[2]);
    assert!(asked.len() <= 5, "{asked:?}");
    let read = account.read_offline().await;
    let newest = ["mail4", "mail5", "mail6", "mail7"];
    assert_eq!(read, newest[newest.len() - (asked.len() - 1)..]);

    let mut account = ShelvedAccount::with_texts(|_| 40).await;
    account.config.settings.download = crate::models::DownloadPolicy::Headers;
    crate::db::testutil::store_settings(&account.ctx.db, &account.config).await;
    assert_eq!(arrive(&mut account, 1).await, [""; 0]);
}

/// A change that the user makes while the texts come goes out first: the texts
/// that are left come later.
#[tokio::test]
async fn a_change_does_not_wait_for_the_texts_of_new_mail() {
    let mut account = ShelvedAccount::with_texts(|_| 40).await;
    let (db, id) = (account.ctx.db.clone(), account.config.id);
    let first = account.row("first").await;
    account.server().put("INBOX", "second", "");
    account.server().meanwhile = Some((
        "BODYSTRUCTURE",
        Box::new(move || {
            meanwhile(&db, move |conn| {
                let payload = serde_json::json!({});
                let thread = first.thread_id;
                repo::actions::enqueue(
                    conn,
                    id,
                    "mark_read",
                    Some(first.id),
                    thread,
                    &payload,
                    None,
                )?;
                Ok(())
            });
        }),
    ));
    account.check().await.unwrap();
    let asked = account
        .server()
        .asked(&["BODYSTRUCTURE", "BODY.PEEK[TEXT]", "STORE"]);
    assert_eq!(asked, ["BODYSTRUCTURE", "STORE"]);
    assert!(account.text_waits().await);
}

/// A text that the server turns down, or whose structure can't be read, holds
/// up neither the check nor the mail after it.
#[tokio::test]
async fn new_mail_whose_text_fails_still_comes() {
    for sizes in [(|_| 40) as fn(u32) -> usize, |_| 0] {
        let mut account = ShelvedAccount::with_texts(sizes).await;
        account.server().denied = Some(("BODY.PEEK[TEXT]", 1));
        account.server().put("INBOX", "second", "");
        account.server().put("Lists", "third", "\\Seen");
        account.check().await.unwrap();
        account.assert_in_step().await;
        assert!(account.text_waits().await);
        account.check().await.unwrap();
        account.assert_in_step().await;
    }
}
