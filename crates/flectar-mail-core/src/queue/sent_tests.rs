use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::{Core, config::Paths, db::testutil};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

const CERT: &str = include_str!("../../tests/fixtures/tls/server.pem");
const KEY: &str = include_str!("../../tests/fixtures/tls/server-key.pem");
const RAW: &[u8] = b"Message-ID: <submission@test.dev>\r\nX-Flectar-Submission-ID: submission@test.dev\r\nFrom: me@test.dev\r\nTo: alice@test.dev\r\nSubject: Status\r\n\r\nFor Alice only.\r\n";

pub(crate) async fn local_outgoing() -> (
    tempfile::TempDir,
    Core,
    AccountConfig,
    repo::actions::PendingAction,
) {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let dir = core.paths.mail_dir(1);
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let path = dir.join("sent.eml");
    tokio::fs::write(&path, RAW).await.unwrap();
    let (config, action) = core.db.write(move |conn| {
        testutil::seed_account(conn);
        conn.execute("UPDATE folders SET role='sent', path='Sent', uidvalidity=7", [])?;
        let (thread, id) = testutil::seed_message(conn, "me@test.dev", "Status", false);
        conn.execute("UPDATE messages SET is_outgoing=1, uid=NULL, message_id='submission@test.dev', raw_path=?1 WHERE id=?2", rusqlite::params![path.to_str().unwrap(), id])?;
        repo::actions::enqueue(conn, 1, "append_sent", Some(id), Some(thread), &serde_json::json!({}), None)?;
        Ok((repo::accounts::get_config(conn, 1)?.unwrap(), repo::actions::due(conn, 1, now_ms(), 10)?.remove(0)))
    }).await.unwrap();
    (temp, core, config, action)
}

#[derive(Clone, Copy)]
enum Reply {
    Receipt,
    NoUidPlus,
    Disconnect,
    Reject,
}
/// How the server answers a search by header.
#[derive(Clone, Copy)]
enum Searches {
    Answered,
    /// Every one is turned down.
    Refused,
    /// The one by Message-ID is turned down.
    RefusedByMessageId,
}
struct Server {
    port: u16,
    appends: Arc<AtomicUsize>,
    /// The flags the last APPEND gave.
    append_flags: Arc<std::sync::Mutex<String>>,
    task: tokio::task::JoinHandle<()>,
}
impl Server {
    async fn start(reply: Reply, existing: bool, marker_preserved: bool) -> Self {
        Self::start_keeping(reply, existing, marker_preserved, false).await
    }

    /// A server whose Sent folder keeps new keywords when `keywords`.
    async fn start_keeping(
        reply: Reply,
        existing: bool,
        marker_preserved: bool,
        keywords: bool,
    ) -> Self {
        Self::start_searching(
            reply,
            existing,
            marker_preserved,
            keywords,
            Searches::Answered,
        )
        .await
    }

    /// A server that answers searches by header as `searches` says.
    async fn start_searching(
        reply: Reply,
        existing: bool,
        marker_preserved: bool,
        keywords: bool,
        searches: Searches,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let appends = Arc::new(AtomicUsize::new(0));
        let count = appends.clone();
        let append_flags = Arc::new(std::sync::Mutex::new(String::new()));
        let flags_seen = append_flags.clone();
        let task = tokio::spawn(async move {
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
            let mut stored = existing;
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(acceptor.accept(tcp).await.unwrap());
                stream.write_all(b"* OK ready\r\n").await.unwrap();
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    let (tag, command) = line.trim_end().split_once(' ').unwrap();
                    let response = if command.starts_with("LOGIN ") {
                        format!("{tag} OK logged in\r\n")
                    } else if command == "CAPABILITY" {
                        format!("* CAPABILITY IMAP4rev1 UIDPLUS\r\n{tag} OK capabilities\r\n")
                    } else if command.starts_with("SELECT ") {
                        // The receipt must win over UIDNEXT, including concurrent deliveries.
                        let kept = if keywords {
                            "* OK [PERMANENTFLAGS (\\Seen \\*)] kept\r\n"
                        } else {
                            ""
                        };
                        format!(
                            "* FLAGS (\\Seen)\r\n* 1 EXISTS\r\n{kept}* OK [UIDVALIDITY 7] valid\r\n* OK [UIDNEXT 40] next\r\n{tag} OK selected\r\n"
                        )
                    } else if command.starts_with("UID SEARCH HEADER ") {
                        let refused = match searches {
                            Searches::Answered => false,
                            Searches::Refused => true,
                            Searches::RefusedByMessageId => command.contains(" Message-ID "),
                        };
                        let found = stored
                            && marker_preserved
                            && command.contains("X-Flectar-Submission-ID");
                        if refused {
                            format!("{tag} NO [SERVERBUG] Internal error occurred\r\n")
                        } else {
                            format!(
                                "* SEARCH{}\r\n{tag} OK searched\r\n",
                                if found { " 99" } else { "" }
                            )
                        }
                    } else if command.starts_with("UID FETCH ") {
                        assert!(command.contains("X-FLECTAR-SUBMISSION-ID"));
                        let header = "Message-ID: <rewritten@server>\r\nX-Flectar-Submission-ID: submission@test.dev\r\nSubject: Status\r\n\r\n";
                        format!(
                            "* 1 FETCH (UID 99 FLAGS (\\Seen) BODY[HEADER.FIELDS (MESSAGE-ID X-FLECTAR-SUBMISSION-ID SUBJECT)] {{{}}}\r\n{header})\r\n{tag} OK fetched\r\n",
                            header.len()
                        )
                    } else if command.starts_with("APPEND ") {
                        *flags_seen.lock().unwrap() = command
                            .split_once('(')
                            .and_then(|(_, rest)| rest.split_once(')'))
                            .map(|(flags, _)| flags.to_owned())
                            .unwrap_or_default();
                        if matches!(reply, Reply::Reject) {
                            stream
                                .write_all(format!("{tag} NO [OVERQUOTA] rejected\r\n").as_bytes())
                                .await
                                .unwrap();
                            continue;
                        }
                        let size: usize = command
                            .rsplit_once('{')
                            .unwrap()
                            .1
                            .trim_end_matches('}')
                            .parse()
                            .unwrap();
                        stream.write_all(b"+ continue\r\n").await.unwrap();
                        let mut literal = vec![0; size + 2];
                        stream.read_exact(&mut literal).await.unwrap();
                        assert_eq!(&literal[..size], RAW);
                        assert_eq!(&literal[size..], b"\r\n");
                        count.fetch_add(1, Ordering::SeqCst);
                        stored = true;
                        match reply {
                            Reply::Disconnect => break,
                            Reply::Receipt => {
                                format!("* 2 EXISTS\r\n{tag} OK [APPENDUID 7 99] appended\r\n")
                            }
                            Reply::NoUidPlus => format!("{tag} OK appended\r\n"),
                            Reply::Reject => unreachable!(),
                        }
                    } else if command == "LOGOUT" {
                        stream
                            .write_all(
                                format!("* BYE closing\r\n{tag} OK logged out\r\n").as_bytes(),
                            )
                            .await
                            .unwrap();
                        break;
                    } else {
                        panic!("unexpected command: {command}");
                    };
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            }
        });
        Self {
            port,
            appends,
            append_flags,
            task,
        }
    }
    async fn connect(&self) -> Session {
        imap::connect_with_settings(
            "127.0.0.1",
            self.port,
            imap::ImapCredentials::Password {
                user: "me".into(),
                password: "password".into(),
            },
            &MailConnectionSettings {
                trusted_certificate_pem: CERT.into(),
                ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
            },
        )
        .await
        .unwrap()
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn sent_append_uses_receipt_and_persisted_uid_on_retry() {
    let (_temp, core, config, action) = local_outgoing().await;
    let server = Server::start(Reply::Receipt, false, false).await;
    let mut session = server.connect().await;
    append_sent_action(&core.sync_ctx(), &config, &mut session, &action)
        .await
        .unwrap();
    let id = action.message_id.unwrap();
    assert_eq!(
        core.db
            .read(move |c| repo::messages::get_row(c, id))
            .await
            .unwrap()
            .unwrap()
            .uid,
        Some(99)
    );
    // Even if both headers were stripped, the recorded UID wins.
    append_sent_action(&core.sync_ctx(), &config, &mut session, &action)
        .await
        .unwrap();
    assert_eq!(server.appends.load(Ordering::SeqCst), 1);
    assert!(
        core.db
            .read(|c| repo::actions::due(c, 1, now_ms(), 10))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn sent_append_without_uidplus_completes_without_post_append_command() {
    let (_temp, core, config, action) = local_outgoing().await;
    let server = Server::start(Reply::NoUidPlus, false, true).await;
    append_sent_action(
        &core.sync_ctx(),
        &config,
        &mut server.connect().await,
        &action,
    )
    .await
    .unwrap();
    assert_eq!(server.appends.load(Ordering::SeqCst), 1);
    assert!(
        core.db
            .read(|c| repo::actions::due(c, 1, now_ms(), 10))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn sent_append_lost_response_recovers_by_marker_without_appending_again() {
    for marker in [true, false] {
        let (_temp, core, config, action) = local_outgoing().await;
        let server = Server::start(Reply::Disconnect, false, marker).await;
        let mut session = server.connect().await;
        assert!(
            append_sent_action(&core.sync_ctx(), &config, &mut session, &action)
                .await
                .is_err()
        );
        drop(session);
        let retry = core
            .db
            .read(|c| Ok(repo::actions::due(c, 1, now_ms(), 10)?.remove(0)))
            .await
            .unwrap();
        assert_eq!(retry.payload["sentAppendStarted"], true);
        let mut session = server.connect().await;
        let outcome = append_sent_action(&core.sync_ctx(), &config, &mut session, &retry).await;
        assert_eq!(outcome.is_ok(), marker, "{outcome:?}");
        assert_eq!(server.appends.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn sent_append_reuses_rewritten_existing_copy() {
    let (_temp, core, config, action) = local_outgoing().await;
    let server = Server::start(Reply::Receipt, true, true).await;
    append_sent_action(
        &core.sync_ctx(),
        &config,
        &mut server.connect().await,
        &action,
    )
    .await
    .unwrap();
    assert_eq!(server.appends.load(Ordering::SeqCst), 0);
}

/// A server that won't search its Sent folder can't show a copy is there,
/// so the first copy goes up all the same (#939).
#[tokio::test]
async fn a_sent_copy_goes_up_where_the_server_refuses_to_search() {
    let (_temp, core, config, action) = local_outgoing().await;
    let server =
        Server::start_searching(Reply::Receipt, false, false, false, Searches::Refused).await;
    append_sent_action(
        &core.sync_ctx(),
        &config,
        &mut server.connect().await,
        &action,
    )
    .await
    .unwrap();
    assert_eq!(server.appends.load(Ordering::SeqCst), 1);
}

/// After an APPEND that may have gone through, a refused search leaves the
/// copy unconfirmed, and no second one goes up.
#[tokio::test]
async fn an_interrupted_sent_copy_stays_held_back_where_the_server_refuses_to_search() {
    let (_temp, core, config, mut action) = local_outgoing().await;
    action.payload["sentAppendStarted"] = true.into();
    let server =
        Server::start_searching(Reply::Receipt, true, true, false, Searches::Refused).await;
    let error = append_sent_action(
        &core.sync_ctx(),
        &config,
        &mut server.connect().await,
        &action,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, CoreError::Other(message) if message.contains("could not be confirmed")),
        "{error:?}"
    );
    assert_eq!(server.appends.load(Ordering::SeqCst), 0);
}

/// A copy one search finds is the copy, though the server turned the other
/// search down.
#[tokio::test]
async fn a_sent_copy_one_search_finds_counts_though_the_other_is_refused() {
    let (_temp, core, config, action) = local_outgoing().await;
    let server = Server::start_searching(
        Reply::Receipt,
        true,
        true,
        false,
        Searches::RefusedByMessageId,
    )
    .await;
    append_sent_action(
        &core.sync_ctx(),
        &config,
        &mut server.connect().await,
        &action,
    )
    .await
    .unwrap();
    assert_eq!(server.appends.load(Ordering::SeqCst), 0);
    let id = action.message_id.unwrap();
    let row = core
        .db
        .read(move |c| repo::messages::get_row(c, id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.uid, Some(99));
}

/// A send that checks first can't tell whether another device sent it when
/// the server won't search its Sent folder. Taking the refusal for a Sent
/// folder without the copy said it never went out, so it went again (#939).
#[tokio::test]
async fn a_send_cant_tell_it_went_out_where_the_server_refuses_to_search() {
    let (_temp, core, mut config, _) = local_outgoing().await;
    let server =
        Server::start_searching(Reply::Receipt, true, true, false, Searches::Refused).await;
    // The server files what goes out through it, so a Sent folder without
    // the copy would say it didn't go out.
    config.settings.sent_copy_policy = SentCopyPolicy::Server;
    config.incoming_host = "127.0.0.1".into();
    config.incoming_port = server.port;
    config.settings.connection = MailConnectionSettings {
        trusted_certificate_pem: CERT.into(),
        ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
    };
    let ctx = core.sync_ctx();
    crate::accounts::credentials::store_async(
        ctx.credentials.clone(),
        config.id,
        crate::accounts::credentials::Slot::Password,
        "password".into(),
    )
    .await
    .unwrap();
    assert_eq!(
        went_out(&ctx, &config, "submission@test.dev")
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn sent_append_rejection_does_not_send_literal() {
    let (_temp, core, config, action) = local_outgoing().await;
    let server = Server::start(Reply::Reject, false, true).await;
    let error = append_sent_action(
        &core.sync_ctx(),
        &config,
        &mut server.connect().await,
        &action,
    )
    .await
    .unwrap_err();
    assert!(is_permanent(&error), "{error}");
    assert_eq!(server.appends.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sent_receipt_does_not_undo_moves_or_use_stale_uidvalidity() {
    for moved in [true, false] {
        let (_temp, core, _, action) = local_outgoing().await;
        let id = action.message_id.unwrap();
        let action_copy = action.clone();
        core.db.write(move |c| {
            if moved {
                c.execute("INSERT INTO folders (id, account_id, path, role) VALUES (2,1,'Trash','trash')", [])?;
                c.execute("UPDATE messages SET folder_id=2", [])?;
            } else { c.execute("UPDATE folders SET uidvalidity=8", [])?; }
            finish_sent_filing_in_db(c, &action_copy, 1, Some(7), Some(99))
        }).await.unwrap();
        let row = core
            .db
            .read(move |c| repo::messages::get_row(c, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.uid, None);
        assert_eq!(row.folder_id, Some(if moved { 2 } else { 1 }));
    }
}

#[tokio::test]
async fn sent_copy_policy_setting_preserves_other_account_settings() {
    let (_temp, core, _, _) = local_outgoing().await;
    core.set_account_mail_history(1, MailHistory::OneYear)
        .await
        .unwrap();
    core.set_account_sent_copy_policy(1, SentCopyPolicy::Client)
        .await
        .unwrap();
    let settings = core
        .db
        .read(|c| Ok(repo::accounts::get_config(c, 1)?.unwrap().settings))
        .await
        .unwrap();
    assert_eq!(settings.sent_copy_policy, SentCopyPolicy::Client);
    assert_eq!(settings.mail_history, MailHistory::OneYear);
}

#[tokio::test]
async fn message_format_setting_preserves_other_account_settings() {
    let (_temp, core, _, _) = local_outgoing().await;
    core.set_account_sent_copy_policy(1, SentCopyPolicy::Client)
        .await
        .unwrap();
    core.set_account_message_format(1, MessageFormat::PlainText, false)
        .await
        .unwrap();
    let settings = core
        .db
        .read(|c| Ok(repo::accounts::get_config(c, 1)?.unwrap().settings))
        .await
        .unwrap();
    assert_eq!(settings.message_format, MessageFormat::PlainText);
    assert!(!settings.plain_text_replies);
    assert_eq!(settings.sent_copy_policy, SentCopyPolicy::Client);
}

#[tokio::test]
async fn only_pop3_accounts_remove_mail_from_their_server() {
    let (_temp, core, _, _) = local_outgoing().await;
    let refused = core
        .set_account_keep_on_server(1, KeepOnServer::UntilDeleted)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("POP3"), "{refused}");
    let settings = core
        .db
        .read(|c| Ok(repo::accounts::get_config(c, 1)?.unwrap().settings))
        .await
        .unwrap();
    assert_eq!(settings.keep_on_server, KeepOnServer::Always);
}

#[tokio::test]
async fn a_copy_that_asks_for_a_receipt_is_kept_as_answered_where_the_folder_can() {
    for keywords in [true, false] {
        let (_temp, core, config, action) = local_outgoing().await;
        let id = action.message_id.unwrap();
        core.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE messages SET receipt_to = '[{\"email\":\"me@test.dev\"}]' WHERE id = ?1",
                    [id],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let server = Server::start_keeping(Reply::Receipt, false, false, keywords).await;
        let mut session = server.connect().await;
        append_sent_action(&core.sync_ctx(), &config, &mut session, &action)
            .await
            .unwrap();
        let flags = server.append_flags.lock().unwrap().clone();
        // RFC 3503 section 3.3, only where PERMANENTFLAGS keeps the keyword.
        let expected = if keywords {
            "\\Seen $MDNSent"
        } else {
            "\\Seen"
        };
        assert_eq!(flags, expected, "keywords kept: {keywords}");
    }
}

#[tokio::test]
async fn sent_message_keeps_its_attachments_and_paperclip_flag() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let smtp_port = listener.local_addr().unwrap().port();
    let smtp_task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(tcp);
        stream.write_all(b"220 test.local ESMTP\r\n").await.unwrap();
        let mut in_data = false;
        loop {
            let mut line = String::new();
            if stream.read_line(&mut line).await.unwrap() == 0 {
                break;
            }
            if in_data {
                if line == ".\r\n" {
                    in_data = false;
                    stream.write_all(b"250 2.0.0 OK queued\r\n").await.unwrap();
                }
                continue;
            }
            let upper = line.to_ascii_uppercase();
            if upper.starts_with("EHLO ") || upper.starts_with("HELO ") {
                stream
                    .write_all(b"250-test.local\r\n250 8BITMIME\r\n")
                    .await
                    .unwrap();
            } else if upper.starts_with("MAIL FROM:") || upper.starts_with("RCPT TO:") {
                stream.write_all(b"250 2.1.0 OK\r\n").await.unwrap();
            } else if upper.starts_with("DATA") {
                in_data = true;
                stream
                    .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                    .await
                    .unwrap();
            } else if upper.starts_with("QUIT") {
                stream.write_all(b"221 Bye\r\n").await.unwrap();
                break;
            } else {
                stream.write_all(b"250 OK\r\n").await.unwrap();
            }
        }
    });

    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let staging_dir = core.paths.draft_attachments_dir();
    tokio::fs::create_dir_all(&staging_dir).await.unwrap();
    let attachment_bytes = b"%PDF-1.7\nhello sent attachment\n".to_vec();
    let staged_file = staging_dir.join("report.pdf");
    tokio::fs::write(&staged_file, &attachment_bytes)
        .await
        .unwrap();

    let (config, action, thread_id, draft_id) = core
        .db
        .write(move |conn| {
            testutil::seed_account(conn);
            conn.execute(
                "UPDATE accounts SET smtp_host = '127.0.0.1', smtp_port = ?1 WHERE id = 1",
                [smtp_port],
            )?;
            let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
            settings.connection.smtp_security = ConnectionSecurity::None;
            settings.connection.smtp_login = LoginMethod::None;
            repo::accounts::set_settings(conn, 1, &settings)?;
            conn.execute("UPDATE folders SET role = 'sent', path = 'Sent'", [])?;
            let config = repo::accounts::get_config(conn, 1)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &config)?;
            let (thread_id, draft_id) =
                testutil::seed_message(conn, &config.email, "Quarterly report", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1, has_attachments = 0,
                        to_json = '[{\"email\":\"alice@test.dev\"}]'
                 WHERE id = ?1",
                [draft_id],
            )?;
            conn.execute(
                "INSERT INTO draft_attachments (draft_id, file_path, filename, mime_type)
                 VALUES (?1, ?2, 'report.pdf', 'application/pdf')",
                rusqlite::params![draft_id, staged_file.to_str().unwrap()],
            )?;
            repo::actions::enqueue(
                conn,
                1,
                "send",
                Some(draft_id),
                Some(thread_id),
                &serde_json::json!({ "draftId": draft_id }),
                None,
            )?;
            let config = repo::accounts::get_config(conn, 1)?.unwrap();
            let action = repo::actions::due(conn, 1, now_ms(), 10)?.remove(0);
            Ok((config, action, thread_id, draft_id))
        })
        .await
        .unwrap();

    send_action(&core.sync_ctx(), &config, &action)
        .await
        .unwrap();
    smtp_task.await.unwrap();

    let (has_attachments, thread_attachment_count, raw_path, attachments) = core
        .db
        .read(move |conn| {
            let has_attachments: i64 = conn.query_row(
                "SELECT has_attachments FROM messages WHERE id = ?1",
                [draft_id],
                |row| row.get(0),
            )?;
            let thread_attachment_count: i64 = conn.query_row(
                "SELECT attachment_count FROM threads WHERE id = ?1",
                [thread_id],
                |row| row.get(0),
            )?;
            let raw_path: Option<String> = conn.query_row(
                "SELECT raw_path FROM messages WHERE id = ?1",
                [draft_id],
                |row| row.get(0),
            )?;
            let mut stmt = conn.prepare(
                "SELECT filename, mime_type, size, part_id, is_inline
                 FROM attachments WHERE message_id = ?1",
            )?;
            let rows = stmt
                .query_map([draft_id], |row| {
                    Ok((
                        row.get::<_, Option<String>>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<i64>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((has_attachments, thread_attachment_count, raw_path, rows))
        })
        .await
        .unwrap();

    assert_eq!(has_attachments, 1);
    assert_eq!(thread_attachment_count, 1);
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0].0.as_deref(), Some("report.pdf"));
    assert_eq!(attachments[0].1.as_deref(), Some("application/pdf"));
    assert_eq!(attachments[0].2, Some(attachment_bytes.len() as i64));
    assert_eq!(attachments[0].4, 0);
    let part_id = attachments[0].3.as_deref().expect("part_id recorded");
    let raw = tokio::fs::read(raw_path.expect("raw_path recorded"))
        .await
        .unwrap();
    let (extracted, name) = crate::mime::extract_attachment(&raw, part_id).unwrap();
    assert_eq!(name.as_deref(), Some("report.pdf"));
    assert_eq!(extracted, attachment_bytes);
}

/// An account that sends without encryption or signing in, and a message of
/// it waiting to go out now.
async fn waiting_send() -> (tempfile::TempDir, Core, AccountConfig, i64) {
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let (config, send) = core
        .db
        .write(|conn| {
            testutil::seed_account(conn);
            conn.execute("UPDATE accounts SET smtp_host = '127.0.0.1'", [])?;
            let mut settings = repo::accounts::get_config(conn, 1)?.unwrap().settings;
            settings.connection.smtp_security = ConnectionSecurity::None;
            settings.connection.smtp_login = LoginMethod::None;
            repo::accounts::set_settings(conn, 1, &settings)?;
            let config = repo::accounts::get_config(conn, 1)?.unwrap();
            repo::sender_identities::ensure_primary(conn, &config)?;
            let (thread, draft) =
                testutil::seed_message(conn, &config.email, "Monday plans", false);
            conn.execute(
                "UPDATE messages SET is_draft = 1,
                        to_json = '[{\"email\":\"alice@test.dev\"}]'
                 WHERE id = ?1",
                [draft],
            )?;
            let send = repo::actions::enqueue(
                conn,
                1,
                "send",
                Some(draft),
                Some(thread),
                &serde_json::json!({ "draftId": draft }),
                None,
            )?;
            Ok((config, send))
        })
        .await
        .unwrap();
    (temp, core, config, send)
}

/// Sends what is due, as the account's own worker does, to the port `ports`
/// gives at the time.
fn send_worker(
    core: &Core,
    mut config: AccountConfig,
    ports: tokio::sync::watch::Receiver<u16>,
) -> tokio::task::JoinHandle<()> {
    let ctx = core.sync_ctx();
    tokio::spawn(async move {
        loop {
            config.smtp_port = *ports.borrow();
            let _ = execute_due_sends(&ctx, &config).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
}

/// A server that opens every connection with `greeting`, takes any message,
/// and counts the ones it took. Without a greeting it hangs up at once.
pub(super) async fn smtp_server(greeting: &'static str) -> (u16, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let taken = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&taken);
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            if greeting.is_empty() {
                continue;
            }
            let mut stream = BufReader::new(tcp);
            let _ = stream.write_all(greeting.as_bytes()).await;
            let (mut line, mut in_data) = (String::new(), false);
            while stream.read_line(&mut line).await.unwrap_or(0) != 0 {
                let answer = match line.trim_end() {
                    "." if in_data => {
                        in_data = false;
                        count.fetch_add(1, Ordering::SeqCst);
                        "250 Queued\r\n"
                    }
                    _ if in_data => "",
                    "DATA" => {
                        in_data = true;
                        "354 Continue\r\n"
                    }
                    "QUIT" => break,
                    _ => "250 OK\r\n",
                };
                if stream.write_all(answer.as_bytes()).await.is_err() {
                    break;
                }
                line.clear();
            }
        }
    });
    (port, taken)
}

async fn action(core: &Core, id: i64) -> repo::actions::PendingAction {
    core.db
        .read(move |conn| repo::actions::get(conn, id))
        .await
        .unwrap()
        .unwrap()
}

/// Offline for a moment, as just after a device wakes: the message goes out
/// by itself once the server can be reached.
#[tokio::test]
async fn a_send_waits_out_a_short_time_offline_and_goes_out_once() {
    let (_temp, core, config, send) = waiting_send().await;
    let (closed, _port_in_use) = crate::net::closed_loopback_port().await;
    let (open, taken) = smtp_server("220 localhost ESMTP\r\n").await;
    let (port, ports) = tokio::sync::watch::channel(closed);
    let worker = send_worker(&core, config, ports);

    let waiting = core.wait_for_send(send);
    tokio::pin!(waiting);
    let early = tokio::time::timeout(Duration::from_secs(2), &mut waiting).await;
    assert!(early.is_err(), "{early:?}");
    let pending = action(&core, send).await;
    assert!(
        matches!(pending.state.as_str(), "pending" | "inflight"),
        "{}",
        pending.state
    );
    assert_eq!(pending.attempts, 0);

    port.send(open).unwrap();
    waiting.await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    worker.abort();
    assert_eq!(taken.load(Ordering::SeqCst), 1);
    assert_eq!(action(&core, send).await.state, "done");
}

/// The network stays away: after the fifth try the message is taken back,
/// and nothing sends it later.
#[tokio::test]
async fn a_send_that_reaches_no_server_is_taken_back_and_its_draft_kept() {
    let (_temp, core, config, send) = waiting_send().await;
    let (closed, _port_in_use) = crate::net::closed_loopback_port().await;
    let (open, taken) = smtp_server("220 localhost ESMTP\r\n").await;
    let (port, ports) = tokio::sync::watch::channel(closed);
    let worker = send_worker(&core, config, ports);

    let started = Instant::now();
    let error = core.wait_for_send(send).await.unwrap_err();
    assert!(error.to_string().contains("could not connect"), "{error}");
    // Its waits of 1, 2 and 4 seconds at least, each a quarter shorter at most.
    let waited = started.elapsed();
    assert!(waited > Duration::from_secs(5), "{waited:?}");

    let taken_back = action(&core, send).await;
    assert_eq!(taken_back.state, "cancelled");
    let draft = taken_back.message_id.unwrap();
    let is_draft = core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT is_draft FROM messages WHERE id = ?1",
                [draft],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(is_draft);
    port.send(open).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    worker.abort();
    assert_eq!(taken.load(Ordering::SeqCst), 0);
}

/// The person can take the message back between two tries.
#[tokio::test]
async fn a_send_that_reached_no_server_yet_can_be_taken_back() {
    let (_temp, core, config, send) = waiting_send().await;
    let (closed, _port_in_use) = crate::net::closed_loopback_port().await;
    let (_port, ports) = tokio::sync::watch::channel(closed);
    let worker = send_worker(&core, config, ports);
    let waiter = tokio::spawn({
        let core = core.clone();
        async move { core.wait_for_send(send).await }
    });
    while !tried(&core, send) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    while !core.cancel_send(send).await.unwrap() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let error = waiter.await.unwrap().unwrap_err();
    worker.abort();
    assert!(error.to_string().contains("cancelled"), "{error}");
}

/// Undo during a try can't stop it. If the try reaches no server, the message
/// is taken back rather than tried again.
#[tokio::test]
async fn a_send_wanted_back_during_a_try_gets_no_other_one() {
    let (_temp, core, config, send) = waiting_send().await;
    // A try under way, as the queue begins it.
    core.db
        .write(move |conn| repo::actions::claim(conn, send))
        .await
        .unwrap()
        .unwrap();
    let waiter = tokio::spawn({
        let core = core.clone();
        async move { core.wait_for_send(send).await }
    });
    assert!(!core.cancel_send(send).await.unwrap());

    // It reaches no server, and the next one would.
    let wait = core.sync_ctx().pace.account(1).send_unreached(send);
    let retry_at = now_ms() + i64::try_from(wait.as_millis()).unwrap();
    core.db
        .write(move |conn| repo::actions::defer_offline(conn, send, retry_at, "could not connect"))
        .await
        .unwrap();
    let (open, taken) = smtp_server("220 localhost ESMTP\r\n").await;
    let (_port, ports) = tokio::sync::watch::channel(open);
    let worker = send_worker(&core, config, ports);
    let error = waiter.await.unwrap().unwrap_err();
    assert!(error.to_string().contains("could not connect"), "{error}");
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    worker.abort();
    assert_eq!(taken.load(Ordering::SeqCst), 0);
    assert_eq!(action(&core, send).await.state, "cancelled");
}

/// Whether the last try of `send` reached no server.
fn tried(core: &Core, send: i64) -> bool {
    core.sync_ctx().pace.account(1).is_send_unreached(send)
}

/// A connection that opened and then failed is no short time offline: it's
/// reported at once, and wouldn't be tried again within seconds.
#[tokio::test]
async fn a_send_whose_connection_opened_is_reported_at_once() {
    for (greeting, security, state) in [
        (
            "554 5.3.2 No service\r\n",
            ConnectionSecurity::None,
            "failed",
        ),
        (
            "421 4.3.2 Closing connection\r\n",
            ConnectionSecurity::None,
            "cancelled",
        ),
        ("", ConnectionSecurity::None, "cancelled"),
        // Its certificate isn't one the account trusts.
        ("TLS", ConnectionSecurity::Tls, "cancelled"),
    ] {
        let (_temp, core, mut config, send) = waiting_send().await;
        config.settings.connection.smtp_security = security;
        let port = if greeting == "TLS" {
            tls_server().await
        } else {
            smtp_server(greeting).await.0
        };
        let (_port, ports) = tokio::sync::watch::channel(port);
        let worker = send_worker(&core, config, ports);
        let started = now_ms();
        core.wait_for_send(send).await.unwrap_err();
        worker.abort();
        assert!(now_ms() - started < 10_000, "{greeting}");
        assert!(!tried(&core, send), "{greeting}");
        assert_eq!(action(&core, send).await.state, state, "{greeting}");
        if state == "cancelled" {
            let wait = core
                .db
                .read(move |conn| {
                    Ok(conn.query_row(
                        "SELECT not_before FROM pending_actions WHERE id = ?1",
                        [send],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .await
                .unwrap()
                - started;
            let least = if greeting.starts_with("421") {
                30_000
            } else {
                2_000
            };
            assert!(wait >= least, "{greeting}: {wait}");
        }
    }
}

/// A server that shows every connection a certificate and hangs up.
async fn tls_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let _ = crate::sieve::test_server::acceptor().accept(tcp).await;
        }
    });
    port
}

/// Where a mail server stops answering its first connection.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stops {
    /// Before the message is announced (`MAIL`).
    BeforeMail,
    /// While the message goes out.
    InMessage,
    /// Once the message has ended, with no answer to it.
    AfterEnd,
    /// It doesn't stop.
    Never,
}

/// What a [`stopping_server`] saw.
#[derive(Debug, PartialEq)]
enum Seen {
    /// The first connection is where the server stops.
    Stopped,
    /// A message came whole, up to the dot that ends it.
    Message,
    /// A connection ended in the middle of a message.
    CutOff,
}

/// A server whose first connection hangs where `stops` says, and which
/// takes what comes over any other.
async fn stopping_server(stops: Stops) -> (u16, tokio::sync::mpsc::UnboundedReceiver<Seen>) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    // Little room, so a message can't go out whole while nothing reads it.
    socket.set_recv_buffer_size(4096).unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(8).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tell, seen) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut stops = stops;
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let here = std::mem::replace(&mut stops, Stops::Never);
            tokio::spawn(stopping_session(tcp, here, tell.clone()));
        }
    });
    (port, seen)
}

async fn stopping_session(
    tcp: tokio::net::TcpStream,
    stops: Stops,
    tell: tokio::sync::mpsc::UnboundedSender<Seen>,
) {
    let mut stream = BufReader::new(tcp);
    let stop = async |point: Stops| {
        if stops == point {
            let _ = tell.send(Seen::Stopped);
            std::future::pending::<()>().await;
        }
    };
    let _ = stream.write_all(b"220 localhost ESMTP\r\n").await;
    let (mut line, mut in_data) = (String::new(), false);
    loop {
        line.clear();
        if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
            if in_data {
                let _ = tell.send(Seen::CutOff);
            }
            return;
        }
        let answer = match line.trim_end() {
            "." if in_data => {
                in_data = false;
                let _ = tell.send(Seen::Message);
                stop(Stops::AfterEnd).await;
                "250 Queued\r\n"
            }
            _ if in_data => {
                stop(Stops::InMessage).await;
                continue;
            }
            "DATA" => {
                in_data = true;
                "354 Continue\r\n"
            }
            "QUIT" => return,
            command => {
                if command.starts_with("EHLO") {
                    stop(Stops::BeforeMail).await;
                }
                "250 OK\r\n"
            }
        };
        if stream.write_all(answer.as_bytes()).await.is_err() {
            return;
        }
    }
}

/// [`waiting_send`] of an account whose own worker sends to `port`, with a
/// message too large to go out while the server reads none of it.
async fn waiting_large_send(port: u16) -> (tempfile::TempDir, Core, i64) {
    let (temp, core, _, send) = waiting_send().await;
    core.db
        .write(move |conn| {
            // Nothing answers there, and nothing outside this device is asked.
            conn.execute(
                "UPDATE accounts SET smtp_port = ?1, incoming_host = '127.0.0.1',
                        incoming_port = 1",
                [port],
            )?;
            let line = format!("{}\n", "x".repeat(70));
            conn.execute(
                "INSERT OR REPLACE INTO message_bodies (message_id, text_body)
                 SELECT message_id, ?1 FROM pending_actions WHERE id = ?2",
                rusqlite::params![line.repeat(12 * 1024 * 1024 / 71), send],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    (temp, core, send)
}

/// What the server saw next, within a time no working send needs.
async fn next_seen(seen: &mut tokio::sync::mpsc::UnboundedReceiver<Seen>) -> Seen {
    tokio::time::timeout(Duration::from_secs(60), seen.recv())
        .await
        .expect("the mail server heard nothing more")
        .unwrap()
}

/// Asserts that the send ended as one that may have gone out, and that the
/// new worker doesn't send it again.
async fn assert_asks_to_check_sent(
    core: &Core,
    send: i64,
    seen: &mut tokio::sync::mpsc::UnboundedReceiver<Seen>,
) {
    let ended = tokio::time::timeout(Duration::from_secs(10), core.wait_for_send(send))
        .await
        .expect("the send stayed on Sending")
        .unwrap_err();
    assert!(ended.to_string().contains("check Sent"), "{ended}");
    let action = action(core, send).await;
    assert_eq!(action.state, "failed");
    assert_eq!(action.payload["uncertain"], true);
    // What it handed over, so that a copy that arrives can prove it went out.
    let draft = action.message_id.unwrap();
    let named = core
        .db
        .read(move |conn| repo::messages::get_row(conn, draft))
        .await
        .unwrap()
        .unwrap()
        .message_id;
    assert_eq!(action.payload["sent"]["id"].as_str(), named.as_deref());
    assert!(action.payload["sent"]["draft"].is_string());
    let again = tokio::time::timeout(Duration::from_secs(2), seen.recv()).await;
    assert!(again.is_err(), "{again:?}");
}

/// The account's connection starts over while the server leaves a send
/// without an answer. Until the message ends the server can't have taken it,
/// so the new worker sends it. Once it ended the server may have taken it
/// (RFC 5321 section 4.5.3.2.6), so nothing sends it a second time (#1443).
#[tokio::test]
async fn a_send_goes_on_when_its_accounts_connection_starts_over() {
    for stops in [Stops::BeforeMail, Stops::InMessage, Stops::AfterEnd] {
        let (port, mut seen) = stopping_server(stops).await;
        let (_temp, core, send) = waiting_large_send(port).await;
        core.restart_actor(1).await;
        if stops == Stops::AfterEnd {
            assert_eq!(next_seen(&mut seen).await, Seen::Message);
        }
        assert_eq!(next_seen(&mut seen).await, Seen::Stopped, "{stops:?}");
        assert_eq!(action(&core, send).await.state, "inflight", "{stops:?}");

        let mut events = core.bus.subscribe();
        core.restart_actor(1).await;
        if stops == Stops::AfterEnd {
            assert_asks_to_check_sent(&core, send, &mut seen).await;
            // The app hears of it as of any other send that may have gone out.
            let mut told = false;
            while let Ok(event) = events.try_recv() {
                told |= matches!(
                    event,
                    crate::events::CoreEvent::ActionState { action_id, state, .. }
                        if action_id == send && state == "uncertain"
                );
            }
            assert!(told);
            continue;
        }
        assert_eq!(next_seen(&mut seen).await, Seen::Message, "{stops:?}");
        tokio::time::timeout(Duration::from_secs(10), core.wait_for_send(send))
            .await
            .expect("the send stayed on Sending")
            .unwrap();
        let again = tokio::time::timeout(Duration::from_secs(1), seen.recv()).await;
        assert!(again.is_err(), "{stops:?}: {again:?}");
    }
}

/// The server took the message, and this device can't store that it went out,
/// as when its disk is full. It isn't sent a second time.
#[tokio::test]
async fn a_message_the_server_took_is_not_sent_again_when_it_cant_be_filed() {
    let (port, mut seen) = stopping_server(Stops::Never).await;
    let (_temp, core, send) = waiting_large_send(port).await;
    core.db
        .write(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER refuse_filing BEFORE UPDATE OF is_draft ON messages
                 WHEN NEW.is_draft = 0
                 BEGIN SELECT RAISE(ABORT, 'the disk is full'); END;",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core.restart_actor(1).await;
    assert_eq!(next_seen(&mut seen).await, Seen::Message);
    assert_asks_to_check_sent(&core, send, &mut seen).await;
}

/// Another device moved the account to another server while a send was under
/// way. That one can't tell whether the message went out, so nothing sends it
/// there, and the app asks to check Sent (#1443).
#[tokio::test]
async fn a_send_does_not_go_on_at_another_server() {
    let (old, mut seen) = stopping_server(Stops::BeforeMail).await;
    let (new, mut seen_there) = stopping_server(Stops::Never).await;
    let (_temp, core, send) = waiting_large_send(old).await;
    core.restart_actor(1).await;
    assert_eq!(next_seen(&mut seen).await, Seen::Stopped);

    let moved = core.db.write(move |conn| {
        let sql = "UPDATE accounts SET smtp_port = ?1";
        Ok(conn.execute(sql, [new])?)
    });
    moved.await.unwrap();
    let mut events = core.bus.subscribe();
    core.end_sends_elsewhere(1).await;
    core.restart_actor(1).await;
    assert_asks_to_check_sent(&core, send, &mut seen_there).await;
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        told |= matches!(
            event,
            crate::events::CoreEvent::ActionState { action_id, state, .. }
                if action_id == send && state == "uncertain"
        );
    }
    assert!(told);
}

/// Another device moved a JMAP account to another server while a send waited
/// for its next try. The Email it is tied to is one of the old server, which
/// may have sent it. What a server or another device holds for its time goes
/// on waiting, as does what is only still to be filed, and a change made here ends only what is under way (#1443).
#[tokio::test]
async fn a_jmap_send_that_waits_is_not_tried_at_another_server() {
    let (_temp, core, _, tried) = waiting_send().await;
    let queued = core.db.write(move |conn| {
        conn.execute("UPDATE accounts SET mail_protocol = 'jmap'", [])?;
        let prepared = serde_json::json!({ "jmapPreparedEmailId": "E1" });
        repo::actions::set_payload(conn, tried, &prepared)?;
        let send = |payload, at| repo::actions::enqueue(conn, 1, "send", None, None, &payload, at);
        let held = serde_json::json!({
            "jmapPreparedEmailId": "E2",
            "jmapHeld": { "submissionId": "S2", "emailId": "E2" },
        });
        let shared = serde_json::json!({ "jmapPreparedEmailId": "E3", "syncedSend": "s3" });
        let taken =
            serde_json::json!({ "jmapPreparedEmailId": "E4", "jmapSubmissionAccepted": true });
        let waiting = [
            send(held, Some(repo::actions::HELD))?,
            send(shared, Some(repo::actions::HELD))?,
            send(serde_json::json!({}), None)?,
            send(taken, None)?,
        ];
        assert!(repo::actions::end_sends_elsewhere(conn, 1)?.is_empty());
        Ok(waiting)
    });
    let waiting = queued.await.unwrap();
    let mut events = core.bus.subscribe();
    core.end_sends_elsewhere(1).await;
    let ended = action(&core, tried).await;
    assert_eq!(ended.state, "failed");
    assert_eq!(ended.payload["uncertain"], true);
    for send in waiting {
        assert_eq!(action(&core, send).await.state, "pending");
    }
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let crate::events::CoreEvent::ActionState {
            action_id, state, ..
        } = event
        {
            told.push((action_id, state));
        }
    }
    assert_eq!(told, [(tried, "uncertain".to_owned())]);
}

/// The connection starts over after the note that the message is about to end
/// is saved, and before its end goes out. The app can't tell this from an end
/// that did go out, so it asks to check Sent.
#[tokio::test]
async fn a_send_stopped_right_before_the_end_of_its_message_asks_to_check_sent() {
    let (port, mut seen) = stopping_server(Stops::Never).await;
    let (_temp, core, send) = waiting_large_send(port).await;
    let (noting, mut noted) = tokio::sync::mpsc::unbounded_channel();
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    core.db
        .write(move |conn| {
            // Saving the note takes until the test says.
            conn.create_scalar_function(
                "hold_note",
                0,
                rusqlite::functions::FunctionFlags::SQLITE_UTF8,
                move |_| {
                    let _ = noting.send(());
                    let _ = wait.lock().unwrap().recv();
                    Ok(0)
                },
            )?;
            conn.execute_batch(
                "CREATE TEMP TRIGGER hold_note BEFORE UPDATE OF payload ON pending_actions
                 WHEN json_extract(new.payload, '$.smtpEndOfData') = 1
                  AND json_extract(old.payload, '$.smtpEndOfData') IS NULL
                 BEGIN SELECT hold_note(); END",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    core.restart_actor(1).await;
    tokio::time::timeout(Duration::from_secs(60), noted.recv())
        .await
        .expect("the message never came to its end")
        .unwrap();

    let restart = tokio::spawn({
        let core = core.clone();
        async move { core.restart_actor(1).await }
    });
    // The old worker is gone, and its message never ended.
    assert_eq!(next_seen(&mut seen).await, Seen::CutOff);
    go_on.send(()).unwrap();
    restart.await.unwrap();
    assert_asks_to_check_sent(&core, send, &mut seen).await;
}

/// A worker can sit in a call that doesn't give way, such as one to the
/// system. The new one starts, and its send with it, only after that call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_sent_before_the_old_worker_has_ended() {
    let (port, mut seen) = stopping_server(Stops::Never).await;
    let (_temp, core, send) = waiting_large_send(port).await;
    core.db
        .write(move |conn| repo::actions::claim(conn, send))
        .await
        .unwrap()
        .unwrap();
    let (go_on, wait) = std::sync::mpsc::channel::<()>();
    let (busy, is_busy) = tokio::sync::oneshot::channel();
    let old = tokio::spawn(async move {
        let _ = busy.send(());
        let _ = wait.recv();
    });
    let (body_tx, _bodies) = tokio::sync::mpsc::channel(1);
    core.handles.write().await.insert(
        1,
        crate::sync::engine::AccountHandle::for_test_bodies(1, body_tx, old),
    );
    is_busy.await.unwrap();

    let restart = tokio::spawn({
        let core = core.clone();
        async move { core.restart_actor(1).await }
    });
    let early = tokio::time::timeout(Duration::from_secs(1), seen.recv()).await;
    assert!(early.is_err(), "{early:?}");
    assert!(!restart.is_finished());
    assert!(core.handles.read().await.is_empty());
    assert_eq!(action(&core, send).await.state, "inflight");

    go_on.send(()).unwrap();
    restart.await.unwrap();
    assert_eq!(next_seen(&mut seen).await, Seen::Message);
    core.wait_for_send(send).await.unwrap();
}

/// A draft goes out before the move that took it out of Trash did: that move
/// is over, and the message stays sent.
#[tokio::test]
async fn a_send_ends_the_moves_of_its_draft() {
    let (_temp, core, mut config, send) = waiting_send().await;
    let (port, taken) = smtp_server("220 localhost ESMTP\r\n").await;
    config.smtp_port = port;
    let moved = core
        .db
        .write(move |conn| {
            let draft = repo::actions::get(conn, send)?.unwrap().message_id;
            let payload = serde_json::json!({ "srcFolderId": 1, "targetFolderId": 1 });
            repo::actions::enqueue(conn, 1, "move", draft, None, &payload, None)
        })
        .await
        .unwrap();
    execute_due_sends(&core.sync_ctx(), &config).await.unwrap();
    assert_eq!(taken.load(Ordering::SeqCst), 1);
    assert_eq!(action(&core, send).await.state, "done");
    assert_eq!(action(&core, moved).await.state, "cancelled");
}
