//! POP3 accounts through the public API, against in-process POP3 and SMTP
//! servers: setup, download, local folders and actions, and sending, also
//! of a message another device scheduled.

use flectar_mail_core::Core;
use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot,
};
use flectar_mail_core::config::Paths;
use flectar_mail_core::error::{CoreError, Result};
use flectar_mail_core::models::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// A POP3 server holding `maildrop`, recording every command it receives.
async fn pop3_server(maildrop: Vec<(String, String)>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let commands = Arc::new(Mutex::new(Vec::new()));
    let log = commands.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let (read, mut write) = tcp.into_split();
            let mut reader = BufReader::new(read);
            write.write_all(b"+OK ready\r\n").await.unwrap();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let line = line.trim_end().to_owned();
                log.lock().unwrap().push(line.clone());
                let mut words = line.split(' ');
                let command = words.next().unwrap_or_default().to_ascii_uppercase();
                let message = words
                    .next()
                    .and_then(|number| number.parse::<usize>().ok())
                    .and_then(|number| maildrop.get(number.checked_sub(1)?));
                let reply = match (command.as_str(), message) {
                    ("CAPA", _) => "+OK\r\nUSER\r\nUIDL\r\nTOP\r\n.\r\n".to_owned(),
                    ("USER" | "PASS", _) => "+OK\r\n".to_owned(),
                    ("UIDL", _) => {
                        let mut reply = String::from("+OK\r\n");
                        for (index, (uidl, _)) in maildrop.iter().enumerate() {
                            reply.push_str(&format!("{} {uidl}\r\n", index + 1));
                        }
                        reply + ".\r\n"
                    }
                    ("LIST", _) => {
                        let mut reply = String::from("+OK\r\n");
                        for (index, (_, raw)) in maildrop.iter().enumerate() {
                            reply.push_str(&format!("{} {}\r\n", index + 1, raw.len()));
                        }
                        reply + ".\r\n"
                    }
                    ("RETR", Some((_, raw))) => format!("+OK\r\n{raw}.\r\n"),
                    ("QUIT", _) => {
                        let _ = write.write_all(b"+OK bye\r\n").await;
                        break;
                    }
                    _ => "-ERR unsupported\r\n".to_owned(),
                };
                if write.write_all(reply.as_bytes()).await.is_err() {
                    break;
                }
            }
        }
    });
    (port, commands)
}

/// An SMTP server that accepts every sign-in and message, handing each
/// delivered message to the returned channel.
async fn smtp_server() -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let (port, delivered, _sign_ins) = recording_smtp_server().await;
    (port, delivered)
}

/// `smtp_server`, also recording every AUTH command it receives.
async fn recording_smtp_server() -> (
    u16,
    tokio::sync::mpsc::UnboundedReceiver<String>,
    Arc<Mutex<Vec<String>>>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (delivered, received) = tokio::sync::mpsc::unbounded_channel();
    let sign_ins = Arc::new(Mutex::new(Vec::new()));
    let log = sign_ins.clone();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let delivered = delivered.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let mut stream = BufReader::new(tcp);
                stream.write_all(b"220 localhost ESMTP\r\n").await.unwrap();
                loop {
                    let mut line = String::new();
                    if stream.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let verb = line.split([' ', '\r']).next().unwrap_or_default();
                    let reply: &[u8] = match verb.to_ascii_uppercase().as_str() {
                        "EHLO" => b"250-localhost\r\n250 AUTH PLAIN\r\n",
                        "AUTH" => {
                            log.lock().unwrap().push(line.trim_end().to_owned());
                            b"235 Authenticated\r\n"
                        }
                        "DATA" => {
                            stream.write_all(b"354 Continue\r\n").await.unwrap();
                            let mut message = String::new();
                            loop {
                                let mut next = String::new();
                                stream.read_line(&mut next).await.unwrap();
                                if next == ".\r\n" {
                                    break;
                                }
                                message.push_str(&next);
                            }
                            let _ = delivered.send(message);
                            b"250 Queued\r\n"
                        }
                        "QUIT" => {
                            let _ = stream.write_all(b"221 Goodbye\r\n").await;
                            return;
                        }
                        _ => b"250 OK\r\n",
                    };
                    stream.write_all(reply).await.unwrap();
                }
            });
        }
    });
    (port, received, sign_ins)
}

fn incoming(id: &str, subject: &str) -> (String, String) {
    (
        format!("uidl-{id}"),
        format!(
            "Message-ID: <{id}@example.com>\r\nFrom: Alice <alice@example.com>\r\n\
             To: Me <me@example.com>\r\nSubject: {subject}\r\nDate: {}\r\n\r\nHello.\r\n",
            chrono::Utc::now().to_rfc2822()
        ),
    )
}

fn pop3_args(pop3_port: u16, smtp_port: u16) -> AddPasswordAccountArgs {
    AddPasswordAccountArgs {
        email: "me@example.com".into(),
        display_name: Some("Me".into()),
        username: "me".into(),
        password: "secret".into(),
        mail_protocol: MailProtocol::Pop3,
        jmap_url: String::new(),
        ews_url: String::new(),
        incoming_host: "127.0.0.1".into(),
        incoming_port: pop3_port,
        smtp_host: "127.0.0.1".into(),
        smtp_port,
        smtp_password: None,
        connection: MailConnectionSettings::new(ConnectionSecurity::None, ConnectionSecurity::None),
    }
}

async fn wait_for<T, F, Fut>(mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(value) = check().await {
                return value;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("condition not reached in time")
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pop3_account_downloads_files_and_sends_mail_on_this_device() {
    let (pop3_port, pop3_commands) = pop3_server(vec![incoming("hello", "Hello there")]).await;
    let (smtp_port, mut delivered) = smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let account = core
        .add_account_password(pop3_args(pop3_port, smtp_port))
        .await
        .unwrap();
    assert_eq!(account.mail_protocol, MailProtocol::Pop3);

    let thread = wait_for(|| async {
        core.list_threads(View::Inbox, None, Some(account.id), None, None, (None, 50))
            .await
            .unwrap()
            .threads
            .into_iter()
            .next()
    })
    .await;
    assert_eq!(thread.subject, "Hello there");
    assert!(
        pop3_commands
            .lock()
            .unwrap()
            .iter()
            .any(|line| line == "QUIT")
    );

    // The mail can be kept elsewhere, one mbox file per folder.
    let exports = tempfile::tempdir().unwrap();
    let first_export = exports.path().join("first");
    let exported = core
        .export_account_mail(account.id, first_export.clone())
        .await
        .unwrap();
    assert_eq!(
        (exported.folders, exported.messages, exported.missing),
        (1, 1, 0)
    );
    let inbox = std::fs::read_to_string(first_export.join("Inbox.mbox")).unwrap();
    assert!(inbox.starts_with("From alice@example.com "), "{inbox}");
    assert!(inbox.contains("Subject: Hello there\n"), "{inbox}");
    let again = core
        .export_account_mail(account.id, first_export)
        .await
        .unwrap_err();
    assert!(again.to_string().contains("already exists"), "{again}");

    // The mail can't follow the account to a protocol that keeps mail on a
    // server.
    let switched = core
        .add_account_password(AddPasswordAccountArgs {
            mail_protocol: MailProtocol::Imap,
            ..pop3_args(pop3_port, smtp_port)
        })
        .await
        .unwrap_err();
    assert!(switched.to_string().contains("switch"), "{switched}");

    // Folders are local: no command reaches the server.
    let commands_before = pop3_commands.lock().unwrap().len();
    core.create_folder(account.id, None, "Projects".into())
        .await
        .unwrap();
    let folders = core.list_folders(Some(account.id)).await.unwrap();
    let projects = folders
        .iter()
        .find(|folder| folder.display_name == "Projects")
        .unwrap()
        .id;
    let duplicate = core
        .create_folder(account.id, None, "Projects".into())
        .await
        .unwrap_err();
    assert!(duplicate.to_string().contains("already exists"));
    core.rename_folder(projects, "Q&A".into()).await.unwrap();
    let folders = core.list_folders(Some(account.id)).await.unwrap();
    assert!(folders.iter().any(|folder| folder.display_name == "Q&A"));

    // Moving mail completes at once.
    let result = core
        .perform_action(PerformActionArgs {
            kind: ActionKind::Move,
            target: ActionTarget::Threads(vec![thread.id]),
            params: Some(ActionParams {
                target_folder_id: Some(projects),
                ..Default::default()
            }),
        })
        .await
        .unwrap();
    let action_id = *result.action_ids.first().unwrap();
    wait_for(|| async {
        core.db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT state FROM pending_actions WHERE id = ?1",
                    [action_id],
                    |row| row.get::<_, String>(0),
                )?)
            })
            .await
            .ok()
            .filter(|state| state == "done")
    })
    .await;
    let in_folder = core
        .list_threads(
            View::All,
            None,
            Some(account.id),
            None,
            Some(projects),
            (None, 50),
        )
        .await
        .unwrap();
    assert_eq!(in_folder.threads.len(), 1);

    // Deleting the folder deletes its mail and the stored original.
    core.delete_folder(projects).await.unwrap();
    let account_id = account.id;
    let (messages, originals): (i64, i64) = core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*), COUNT(raw_path) FROM messages WHERE account_id = ?1",
                [account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!((messages, originals), (0, 0));
    assert_eq!(pop3_commands.lock().unwrap().len(), commands_before);

    // Sending goes through SMTP into the local Sent folder only.
    let draft_id = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: account.id,
            from: None,
            to: vec![Address {
                name: None,
                email: "friend@example.com".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "From a POP3 account".into(),
            body_text: "Kept on this device.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await
        .unwrap();
    let queued = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(now_ms()),
            remind_at: None,
        })
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(10),
        core.wait_for_send(queued.action_id),
    )
    .await
    .unwrap()
    .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(message.contains("Subject: From a POP3 account"));
    let (folder_role, appends): (String, i64) = core
        .db
        .read(move |conn| {
            Ok((
                conn.query_row(
                    "SELECT f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                     WHERE m.id = ?1",
                    [draft_id],
                    |row| row.get(0),
                )?,
                conn.query_row(
                    "SELECT COUNT(*) FROM pending_actions WHERE kind = 'append_sent'",
                    [],
                    |row| row.get(0),
                )?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(folder_role, roles::SENT);
    assert_eq!(appends, 0);

    // Drafts have no original yet; the export builds one.
    core.save_draft(SaveDraftArgs {
        draft_id: None,
        account_id: account.id,
        from: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Unsent idea".into(),
        body_text: "Still thinking.".into(),
        body_html: None,
        mode: "new".into(),
        in_reply_to_message_id: None,
        in_reply_to_header: None,
        attachments: Vec::new(),
        request_read_receipt: false,
        importance: Default::default(),
    })
    .await
    .unwrap();
    let second_export = exports.path().join("second");
    let exported = core
        .export_account_mail(account.id, second_export.clone())
        .await
        .unwrap();
    assert_eq!(
        (exported.folders, exported.messages, exported.missing),
        (2, 2, 0)
    );
    let drafts = std::fs::read_to_string(second_export.join("Drafts.mbox")).unwrap();
    assert!(drafts.contains("Subject: Unsent idea\n"), "{drafts}");
    let sent = std::fs::read_to_string(second_export.join("Sent.mbox")).unwrap();
    assert!(sent.contains("Subject: From a POP3 account\n"), "{sent}");

    // An edit keeps the account's own proxy and server timeout, which
    // Settings sets apart from the account's form, and checks the servers
    // through that proxy.
    core.set_account_network(
        account.id,
        flectar_mail_core::net::proxy::AccountProxy::Direct,
        flectar_mail_core::ProxyPassword::Keep,
    )
    .await
    .unwrap();
    core.set_account_server_timeout(account.id, 120)
        .await
        .unwrap();
    core.add_account_password(pop3_args(pop3_port, smtp_port))
        .await
        .unwrap();
    assert_eq!(
        core.account_network(account.id).await.unwrap().proxy,
        flectar_mail_core::net::proxy::AccountProxy::Direct
    );
    let config = core
        .list_account_configs()
        .await
        .unwrap()
        .into_iter()
        .find(|config| config.id == account.id)
        .unwrap();
    assert_eq!(config.settings.connection.server_timeout_secs, Some(120));
}

/// Queue a message from `account_id` and wait until it went out.
async fn send(core: &Core, account_id: i64, subject: &str) -> flectar_mail_core::error::Result<()> {
    let draft_id = core
        .save_draft(SaveDraftArgs {
            draft_id: None,
            account_id,
            from: None,
            to: vec![Address {
                name: None,
                email: "friend@example.com".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: subject.into(),
            body_text: "Hello.".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: Vec::new(),
            request_read_receipt: false,
            importance: Default::default(),
        })
        .await?;
    let queued = core
        .queue_send(QueueSendArgs {
            draft_id,
            send_at: Some(now_ms()),
            remind_at: None,
        })
        .await?;
    tokio::time::timeout(
        Duration::from_secs(10),
        core.wait_for_send(queued.action_id),
    )
    .await
    .expect("the send finishes")
}

fn auth_plain(user: &str, password: &str) -> String {
    use base64::Engine;
    format!(
        "AUTH PLAIN {}",
        base64::engine::general_purpose::STANDARD.encode(format!("\0{user}\0{password}"))
    )
}

/// An account is added and its settings saved again once mail is kept on
/// this device, whose account has no address (#609).
#[tokio::test(flavor = "multi_thread")]
async fn an_account_is_added_and_edited_next_to_mail_kept_on_this_device() {
    let (pop3_port, _) = pop3_server(Vec::new()).await;
    let (smtp_port, _delivered) = smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    core.create_device_folder("Saved".into()).await.unwrap();

    let account = core
        .add_account_password(pop3_args(pop3_port, smtp_port))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    let edited = core
        .add_account_password(pop3_args(pop3_port, smtp_port))
        .await
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(edited.id, account.id);
}

/// An edit that leaves the password blank signs in with the saved one and
/// keeps it, while a new account still needs one (#584).
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_without_the_password_keeps_the_saved_one() {
    let (pop3_port, commands) = pop3_server(Vec::new()).await;
    let (smtp_port, _delivered, sign_ins) = recording_smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();

    let mut args = pop3_args(pop3_port, smtp_port);
    args.password = String::new();
    let error = core.add_account_password(args.clone()).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "auth failed: email and password are required"
    );
    assert!(core.list_accounts().await.unwrap().is_empty());

    args.password = "secret".into();
    let account = core.add_account_password(args.clone()).await.unwrap();
    commands.lock().unwrap().clear();
    sign_ins.lock().unwrap().clear();

    args.password = String::new();
    args.display_name = Some("Me, edited".into());
    let edited = core.add_account_password(args.clone()).await.unwrap();
    assert_eq!(edited.id, account.id);
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| command == "PASS secret")
    );
    assert_eq!(
        sign_ins.lock().unwrap().as_slice(),
        [auth_plain("me", "secret")]
    );

    // The saved password is still there for the next edit.
    commands.lock().unwrap().clear();
    core.add_account_password(args).await.unwrap();
    assert!(
        commands
            .lock()
            .unwrap()
            .iter()
            .any(|command| command == "PASS secret")
    );
}

/// Secrets saved in memory, where one of them can be made unreadable, as
/// when two keyring entries match it.
#[derive(Default)]
struct Secrets {
    saved: Mutex<HashMap<(i64, Slot), String>>,
    unreadable: Mutex<Option<(i64, Slot)>>,
}

impl CredentialStore for Secrets {
    fn store(&self, account_id: i64, slot: Slot, secret: &str) -> Result<()> {
        self.saved
            .lock()
            .unwrap()
            .insert((account_id, slot), secret.into());
        Ok(())
    }

    fn load(&self, account_id: i64, slot: Slot) -> Result<String> {
        if *self.unreadable.lock().unwrap() == Some((account_id, slot)) {
            return Err(CoreError::Keyring(
                "Entry is matched by 2 credentials".into(),
            ));
        }
        self.saved
            .lock()
            .unwrap()
            .get(&(account_id, slot))
            .cloned()
            .ok_or_else(|| CoreError::Auth("no stored credential".into()))
    }

    fn delete(&self, account_id: i64, slot: Slot) -> Result<()> {
        self.saved.lock().unwrap().remove(&(account_id, slot));
        Ok(())
    }

    fn delete_all(&self, account_id: i64) -> Result<()> {
        self.saved
            .lock()
            .unwrap()
            .retain(|(id, _), _| *id != account_id);
        Ok(())
    }
}

/// An edit without the password needs one when this device has none saved,
/// as after a restore, and reports a saved one it can't read rather than
/// asking for it again (#584).
#[tokio::test(flavor = "multi_thread")]
async fn an_edit_without_the_password_needs_a_saved_one_it_can_read() {
    let (pop3_port, _) = pop3_server(Vec::new()).await;
    let (smtp_port, _delivered, sign_ins) = recording_smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Secrets::default());
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), secrets.clone())
        .await
        .unwrap();
    let mut args = pop3_args(pop3_port, smtp_port);
    let account = core.add_account_password(args.clone()).await.unwrap();
    sign_ins.lock().unwrap().clear();
    args.password = String::new();

    *secrets.unreadable.lock().unwrap() = Some((account.id, Slot::Password));
    let error = core.add_account_password(args.clone()).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "keyring error: Entry is matched by 2 credentials"
    );

    *secrets.unreadable.lock().unwrap() = None;
    secrets.delete(account.id, Slot::Password).unwrap();
    let error = core.add_account_password(args).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "auth failed: email and password are required"
    );

    // Neither edit got as far as signing in.
    assert!(sign_ins.lock().unwrap().is_empty());
}

/// An SMTP server can sign in with its own username and password, kept
/// through edits that don't repeat the password, or take mail with no
/// sign-in, and an account without one only receives mail (#252).
#[tokio::test(flavor = "multi_thread")]
async fn the_smtp_server_signs_in_on_its_own_or_not_at_all() {
    let (pop3_port, _) = pop3_server(Vec::new()).await;
    let (smtp_port, mut delivered, sign_ins) = recording_smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let last_sign_in = || sign_ins.lock().unwrap().last().cloned().unwrap_or_default();
    let relay = auth_plain("relay-user", "relay-pass");

    let mut args = pop3_args(pop3_port, smtp_port);
    args.connection.smtp_username = Some(" relay-user ".into());
    args.smtp_password = Some("relay-pass".into());
    let account = core.add_account_password(args.clone()).await.unwrap();
    // The setup check signed in as the relay user.
    assert_eq!(
        sign_ins.lock().unwrap().as_slice(),
        std::slice::from_ref(&relay)
    );
    send(&core, account.id, "Through the relay").await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), delivered.recv())
            .await
            .unwrap()
            .unwrap()
            .contains("Subject: Through the relay")
    );
    assert_eq!(last_sign_in(), relay);

    // An edit without the SMTP password keeps the one saved.
    args.smtp_password = None;
    core.add_account_password(args.clone()).await.unwrap();
    assert_eq!(last_sign_in(), relay);

    // Without its own username the SMTP server takes the account's sign-in,
    // and its own password is forgotten.
    args.connection.smtp_username = None;
    core.add_account_password(args.clone()).await.unwrap();
    assert_eq!(last_sign_in(), auth_plain("me", "secret"));
    args.connection.smtp_username = Some("relay-user".into());
    core.add_account_password(args.clone()).await.unwrap();
    assert_eq!(last_sign_in(), auth_plain("relay-user", "secret"));

    // A server that takes mail without a sign-in gets none, and the SMTP
    // login of its own goes.
    args.connection.smtp_login = LoginMethod::None;
    core.add_account_password(args.clone()).await.unwrap();
    let config = core
        .list_account_configs()
        .await
        .unwrap()
        .into_iter()
        .find(|config| config.id == account.id)
        .unwrap();
    assert_eq!(config.settings.connection.smtp_username, None);
    let signed_in = sign_ins.lock().unwrap().len();
    send(&core, account.id, "No sign-in").await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(5), delivered.recv())
            .await
            .unwrap()
            .unwrap()
            .contains("Subject: No sign-in")
    );
    assert_eq!(sign_ins.lock().unwrap().len(), signed_in);

    // Without an SMTP server the account only receives mail.
    args.smtp_host = String::new();
    core.add_account_password(args.clone()).await.unwrap();
    let config = core
        .list_account_configs()
        .await
        .unwrap()
        .into_iter()
        .find(|config| config.id == account.id)
        .unwrap();
    assert!(!config.sends_mail());
    assert_eq!(config.smtp_port, 0);
    assert_eq!(config.settings.connection.smtp_username, None);
    assert_eq!(
        config.settings.connection.smtp_login,
        LoginMethod::Automatic
    );
    let error = send(&core, account.id, "Nowhere to go").await.unwrap_err();
    assert!(error.to_string().contains("only receives mail"), "{error}");
    assert_eq!(sign_ins.lock().unwrap().len(), signed_in);
}

/// A saved SMTP password that can't be read stops sending and edits, rather
/// than signing in to the SMTP server with the account's password instead.
#[tokio::test(flavor = "multi_thread")]
async fn an_smtp_password_that_cant_be_read_is_not_replaced_by_the_accounts() {
    let (pop3_port, _) = pop3_server(Vec::new()).await;
    let (smtp_port, _delivered, sign_ins) = recording_smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(Secrets::default());
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), secrets.clone())
        .await
        .unwrap();
    let mut args = pop3_args(pop3_port, smtp_port);
    args.connection.smtp_username = Some("relay-user".into());
    args.smtp_password = Some("relay-pass".into());
    let account = core.add_account_password(args.clone()).await.unwrap();
    sign_ins.lock().unwrap().clear();
    *secrets.unreadable.lock().unwrap() = Some((account.id, Slot::SmtpPassword));

    let error = send(&core, account.id, "Not as the account")
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Entry is matched by 2 credentials"),
        "{error}"
    );

    args.smtp_password = None;
    let error = core.add_account_password(args).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "keyring error: Entry is matched by 2 credentials"
    );

    assert!(sign_ins.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn how_long_mail_stays_on_the_server_applies_at_once() {
    let (pop3_port, pop3_commands) = pop3_server(vec![incoming("hello", "Hello there")]).await;
    let (smtp_port, _delivered) = smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let account = core
        .add_account_password(pop3_args(pop3_port, smtp_port))
        .await
        .unwrap();
    wait_for(|| async {
        core.list_threads(View::Inbox, None, Some(account.id), None, None, (None, 50))
            .await
            .unwrap()
            .threads
            .into_iter()
            .next()
    })
    .await;
    let removals = || {
        pop3_commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| command.starts_with("DELE"))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(removals().is_empty());

    core.set_account_keep_on_server(account.id, KeepOnServer::UntilDownloaded)
        .await
        .unwrap();
    let settings = core
        .list_account_configs()
        .await
        .unwrap()
        .into_iter()
        .find(|config| config.id == account.id)
        .unwrap()
        .settings;
    assert_eq!(settings.keep_on_server, KeepOnServer::UntilDownloaded);
    // This server refuses DELE, so every later sync asks again.
    wait_for(|| async { removals().first().cloned() }).await;
    assert!(removals().iter().all(|command| command == "DELE 1"));
}

#[tokio::test]
async fn interrupted_mail_writes_are_removed_at_startup() {
    let temp = tempfile::tempdir().unwrap();
    let mail_dir = Paths::for_tests(temp.path()).mail_dir(7);
    std::fs::create_dir_all(&mail_dir).unwrap();
    let partial = mail_dir.join(".message.eml.0123456789abcdef.partial");
    let orphan = mail_dir.join("0123456789abcdef0123456789abcdef.pop3.eml");
    let cache = mail_dir.join("3.1.42.eml");
    for path in [&partial, &orphan, &cache] {
        std::fs::write(path, b"x").unwrap();
    }
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    assert!(!partial.exists());
    // The original goes once the store has been read for what refers to it.
    wait_for(|| async { (!orphan.exists()).then_some(()) }).await;
    assert!(cache.exists());
    // The folder is then marked, and later launches leave its mail unread.
    let swept = mail_dir.join("tmp").join("swept");
    wait_for(|| async { swept.exists().then_some(()) }).await;
}

/// Another device scheduled a message from the account, and Flectar Mail
/// Sync carried it here, where it waits as a draft: it goes out as that
/// device built it, dated when it goes, without its Bcc header.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_another_device_scheduled_goes_out_from_here_as_it_is() {
    let (pop3_port, _) = pop3_server(Vec::new()).await;
    let (smtp_port, mut delivered) = smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let account = core
        .add_account_password(pop3_args(pop3_port, smtp_port))
        .await
        .unwrap();
    let account_id = account.id;
    let mime = b"Message-ID: <later@example.com>\r\nFrom: Me <me@example.com>\r\n\
        To: friend@example.com\r\nBcc: boss@example.com\r\nSubject: Written yesterday\r\n\
        Date: Mon, 2 Nov 2026 09:00:00 +0000\r\n\r\nSent from the phone.\r\n";
    let (draft_id, action_id) = core
        .db
        .write(move |conn| {
            use flectar_mail_core::db::repo::{self, synced_sends};
            let drafts =
                repo::folders::by_role(conn, account_id, roles::DRAFTS)?.expect("a Drafts folder");
            conn.execute(
                "INSERT INTO messages (account_id, folder_id, message_id, subject, from_addr,
                                       date, is_read, is_draft, is_outgoing)
                 VALUES (?1, ?2, 'later@example.com', 'Written yesterday', 'me@example.com',
                         1, 1, 1, 1)",
                rusqlite::params![account_id, drafts.id],
            )?;
            let draft_id = conn.last_insert_rowid();
            let sync_id = "fedcba9876543210fedcba9876543210";
            synced_sends::put_shared(
                conn,
                sync_id,
                &synced_sends::Shared {
                    account_id,
                    message_id: "later@example.com",
                    send_at: now_ms(),
                    origin: "aa",
                    draft_ref: Some("v1"),
                    state: synced_sends::SCHEDULED,
                    error: None,
                    claimed_by: Some("bb"),
                    claim_until: Some(now_ms() + 15 * 60_000),
                    sending: Some("bb"),
                },
                now_ms(),
            )?;
            synced_sends::put_mime(conn, sync_id, Some(mime))?;
            synced_sends::set_shadow(conn, sync_id, Some(draft_id))?;
            // This device's claim holds.
            synced_sends::set_may_send_until(conn, sync_id, Some(now_ms() + 15 * 60_000))?;
            let action_id = repo::actions::enqueue(
                conn,
                account_id,
                "send",
                Some(draft_id),
                None,
                &serde_json::json!({
                    "draftId": draft_id,
                    "asIs": true,
                    "syncedSend": sync_id,
                    "scheduled": true,
                    "sendAt": now_ms(),
                }),
                Some(now_ms()),
            )?;
            synced_sends::set_action(conn, sync_id, Some(action_id))?;
            Ok((draft_id, action_id))
        })
        .await
        .unwrap();
    core.send_now(action_id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), core.wait_for_send(action_id))
        .await
        .unwrap()
        .unwrap();
    let message = tokio::time::timeout(Duration::from_secs(5), delivered.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        message.contains("Message-ID: <later@example.com>"),
        "{message}"
    );
    assert!(message.contains("Subject: Written yesterday"), "{message}");
    assert!(message.contains("Sent from the phone."), "{message}");
    assert!(!message.contains("Bcc:"), "{message}");
    // Matched whole, as a send date such as 22 Nov 2026 contains 2 Nov 2026.
    assert!(
        !message.contains("Mon, 2 Nov 2026 09:00:00"),
        "dated when it went: {message}"
    );
    // The draft kept here became the sent message, in the local Sent folder.
    let (is_draft, role): (bool, String) = core
        .db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT m.is_draft, f.role FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE m.id = ?1",
                [draft_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert!(!is_draft);
    assert_eq!(role, roles::SENT);
}

/// A new account sends with the name typed for it (#1483). Adding it again
/// edits it, and leaves the name chosen for it since.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_account_sends_with_the_name_typed_for_it() {
    use flectar_mail_core::db::repo;
    let (pop3_port, _) = pop3_server(Vec::new()).await;
    let (smtp_port, _delivered) = smtp_server().await;
    let temp = tempfile::tempdir().unwrap();
    let credentials = Arc::new(DevelopmentFileCredentialStore::new(
        temp.path().join("credentials.json"),
    ));
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(temp.path()), credentials)
        .await
        .unwrap();
    let args = || AddPasswordAccountArgs {
        display_name: None,
        ..pop3_args(pop3_port, smtp_port)
    };
    let too_long = Some("x".repeat(257));
    assert!(
        core.add_account_password_named(args(), too_long)
            .await
            .is_err()
    );
    for name in [" Alex\nRivera ", "Someone Else"] {
        let account = core
            .add_account_password_named(args(), Some(name.into()))
            .await
            .unwrap();
        let config = core
            .db
            .read(move |conn| repo::accounts::get_config(conn, account.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(config.settings.sender_name.as_deref(), Some("Alex Rivera"));
    }
}
