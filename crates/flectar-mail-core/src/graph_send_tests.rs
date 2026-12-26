//! Sends of a Microsoft account against a stand-in Exchange SMTP server and
//! a stand-in Graph. Adapted from Nick Gluschenko's tests in nickalie/mail
//! (3dd91db6, 1471c423, c9605d07 and faaf748f).

use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::config::Paths;
use crate::graph::test_server::{MockGraph, Request, Response, grant};
use crate::models::{
    AccountSettings, Address, ConnectionSecurity, MailConnectionSettings, QueueSendArgs,
    SaveDraftArgs, SentCopyPolicy, now_ms, roles,
};
use crate::queue::execute_due_sends;
use base64::Engine;
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const TURNED_OFF: &str = "535 5.7.139 Authentication unsuccessful, SmtpClientAuthentication is disabled for the Tenant. Visit https://aka.ms/smtp_auth_disabled for more information.";

/// The stand-in SMTP server, which refuses every sign-in while `off`.
#[derive(Default)]
struct Smtp {
    port: u16,
    refusal: Mutex<String>,
    off: AtomicBool,
    reject_after_auth: Mutex<Option<&'static str>>,
    sign_ins: AtomicUsize,
    messages: Mutex<Vec<String>>,
}

impl Smtp {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let smtp = Arc::new(Self {
            port: listener.local_addr().unwrap().port(),
            refusal: Mutex::new(TURNED_OFF.into()),
            off: AtomicBool::new(true),
            ..Self::default()
        });
        let server = Arc::clone(&smtp);
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let server = Arc::clone(&server);
                tokio::spawn(async move {
                    let tls = crate::sieve::test_server::acceptor().accept(tcp).await;
                    server.serve(BufReader::new(tls.unwrap())).await;
                });
            }
        });
        smtp
    }

    async fn serve(
        &self,
        mut stream: BufReader<tokio_rustls::server::TlsStream<tokio::net::TcpStream>>,
    ) {
        stream.write_all(b"220 Exchange ready\r\n").await.unwrap();
        let mut line = String::new();
        while stream.read_line(&mut line).await.unwrap_or(0) != 0 {
            let verb = line.split([' ', '\r']).next().unwrap_or_default();
            let reject = *self.reject_after_auth.lock().unwrap();
            let reply = match verb {
                "RCPT" if reject == Some("RCPT") => format!("{TURNED_OFF}\r\n"),
                "EHLO" => "250-Exchange\r\n250 AUTH LOGIN XOAUTH2\r\n".to_owned(),
                "AUTH" => {
                    self.sign_ins.fetch_add(1, Ordering::SeqCst);
                    if self.off.load(Ordering::SeqCst) {
                        format!("{}\r\n", self.refusal.lock().unwrap())
                    } else {
                        "235 2.7.0 Authentication successful\r\n".to_owned()
                    }
                }
                "DATA" => {
                    stream.write_all(b"354 Start mail input\r\n").await.unwrap();
                    let mut message = String::new();
                    while !message.ends_with("\r\n.\r\n") {
                        if stream.read_line(&mut message).await.unwrap_or(0) == 0 {
                            return;
                        }
                    }
                    if reject == Some("DATA") {
                        stream
                            .write_all(format!("{TURNED_OFF}\r\n").as_bytes())
                            .await
                            .unwrap();
                        return;
                    }
                    self.messages.lock().unwrap().push(message);
                    "250 2.0.0 OK\r\n".to_owned()
                }
                _ => "250 2.0.0 OK\r\n".to_owned(),
            };
            if stream.write_all(reply.as_bytes()).await.is_err() {
                return;
            }
            line.clear();
        }
    }

    fn sign_ins(&self) -> usize {
        self.sign_ins.load(Ordering::SeqCst)
    }
}

/// An Outlook work account on the stand-in servers. It has no worker, so only
/// the test sends its mail.
struct Outlook {
    _directory: tempfile::TempDir,
    core: Core,
    smtp: Arc<Smtp>,
    config: AccountConfig,
    refresh_token: String,
}

impl Outlook {
    async fn new() -> Self {
        Self::with_settings(|_| {}).await
    }

    async fn with_settings(adjust: impl FnOnce(&mut AccountSettings)) -> Self {
        Self::with_account(Provider::Microsoft, AuthKind::Oauth2, adjust).await
    }

    /// An account of `provider` that signs in with `auth_kind`, on the same
    /// stand-in servers.
    async fn with_account(
        provider: Provider,
        auth_kind: AuthKind,
        adjust: impl FnOnce(&mut AccountSettings),
    ) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let credentials = Arc::new(DevelopmentFileCredentialStore::new(
            directory.path().join("credentials.json"),
        ));
        let core =
            Core::start_mail_ui_with_credentials(Paths::for_tests(directory.path()), credentials)
                .await
                .unwrap();
        crate::db::testutil::sorted_after_start(&core).await;
        let smtp = Smtp::start().await;
        let mut settings = AccountSettings::new(MailConnectionSettings {
            trusted_certificate_pem: crate::sieve::test_server::CERT.into(),
            ..MailConnectionSettings::new(ConnectionSecurity::Tls, ConnectionSecurity::Tls)
        });
        adjust(&mut settings);
        let smtp_port = smtp.port;
        // A Google account syncs over the Gmail API and sends over SMTP.
        let mail_protocol = match provider {
            Provider::Gmail => MailProtocol::Gmail,
            _ => MailProtocol::Imap,
        };
        let config = core
            .db
            .write(move |conn| {
                let id = repo::accounts::insert(
                    conn,
                    &repo::accounts::NewAccount {
                        email: "megan@contoso.example",
                        display_name: Some("Megan Bowen"),
                        avatar_url: None,
                        provider,
                        auth_kind,
                        mail_protocol,
                        username: "megan@contoso.example",
                        jmap_url: "",
                        jmap_account_id: None,
                        ews_url: "",
                        incoming_host: "127.0.0.1",
                        incoming_port: 993,
                        smtp_host: "127.0.0.1",
                        smtp_port,
                    },
                    &settings,
                )?;
                for (path, role) in [
                    ("INBOX", roles::INBOX),
                    ("Sent Items", roles::SENT),
                    ("Drafts", roles::DRAFTS),
                ] {
                    repo::folders::upsert(conn, id, path, None, Some(role))?;
                }
                Ok(repo::accounts::get_config(conn, id)?.unwrap())
            })
            .await
            .unwrap();
        // The port sets each test's sign-in apart.
        let refresh_token = format!("graph-send-refresh-{smtp_port}");
        if auth_kind == AuthKind::Oauth2 {
            core.tokens
                .store_initial(
                    config.id,
                    "mail-token".into(),
                    Some(3600),
                    Some(refresh_token.clone()),
                    "oauth-client".into(),
                    None,
                )
                .await
                .unwrap();
        } else {
            crate::accounts::credentials::store_async(
                core.sync_ctx().credentials.clone(),
                config.id,
                crate::accounts::credentials::Slot::Password,
                "correct horse battery staple".into(),
            )
            .await
            .unwrap();
        }
        let outlook = Self {
            _directory: directory,
            core,
            smtp,
            config,
            refresh_token,
        };
        outlook.allow(None);
        grant(
            &outlook.refresh_token,
            &SendPermission::Upload.scopes().join(" "),
            None,
        );
        grant(&outlook.refresh_token, "", None);
        outlook
    }

    /// Whether the user let the app send through Graph, which then knows it
    /// by `token`.
    fn allow(&self, token: Option<&str>) {
        grant(&self.refresh_token, MS_MAIL_SEND_SCOPE, token);
    }

    /// A stand-in Graph that gives `responses`, which the user allowed.
    async fn graph(&self, responses: Vec<Response>) -> MockGraph {
        let graph = MockGraph::start(responses).await;
        self.allow(Some(&graph.token));
        graph
    }

    async fn queue(&self, subject: &str, body: &str, send_at: Option<i64>) -> i64 {
        self.queue_with(subject, body, send_at, Vec::new()).await
    }

    async fn queue_with(
        &self,
        subject: &str,
        body: &str,
        send_at: Option<i64>,
        attachments: Vec<crate::models::DraftAttachmentIn>,
    ) -> i64 {
        let to = |email: &str| Address {
            name: None,
            email: email.into(),
        };
        let draft_id = self
            .core
            .save_draft(SaveDraftArgs {
                draft_id: None,
                account_id: self.config.id,
                from: None,
                to: vec![to("alice@fabrikam.example")],
                cc: vec![],
                bcc: vec![to("bob@fabrikam.example")],
                subject: subject.into(),
                body_text: body.into(),
                body_html: None,
                mode: "new".into(),
                in_reply_to_message_id: None,
                in_reply_to_header: None,
                attachments,
                request_read_receipt: false,
                importance: Default::default(),
            })
            .await
            .unwrap();
        let action = self
            .core
            .queue_send(QueueSendArgs {
                draft_id,
                send_at,
                remind_at: None,
            })
            .await
            .unwrap()
            .action_id;
        self.make_due(action).await;
        action
    }

    async fn make_due(&self, action: i64) {
        self.core
            .db
            .write(move |conn| {
                conn.execute(
                    "UPDATE pending_actions SET not_before = ?2 WHERE id = ?1",
                    rusqlite::params![action, now_ms() - 1],
                )?;
                Ok(())
            })
            .await
            .unwrap();
    }

    async fn send_due(&self) -> Result<usize> {
        execute_due_sends(&self.core.sync_ctx(), &self.config)
            .await
            .map(|ran| ran.processed)
    }

    /// The action's state, its attempts, when it may run next and why it last
    /// didn't.
    async fn action(&self, id: i64) -> (String, i64, Option<i64>, Option<String>) {
        self.core
            .db
            .read(move |conn| {
                Ok(conn.query_row(
                    "SELECT state, attempts, not_before, last_error FROM pending_actions
                     WHERE id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )?)
            })
            .await
            .unwrap()
    }

    async fn state(&self, id: i64) -> String {
        self.action(id).await.0
    }

    async fn failure(&self, id: i64) -> String {
        let (state, _, _, error) = self.action(id).await;
        assert_eq!(state, "failed", "{error:?}");
        error.unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        self.core
            .db
            .read(move |conn| Ok(conn.query_row(sql, [], |row| row.get(0))?))
            .await
            .unwrap()
    }

    async fn prefers_graph(&self) -> bool {
        let id = self.config.id;
        self.core
            .db
            .read(move |conn| repo::graph_sends::preferred(conn, id))
            .await
            .unwrap()
    }

    async fn prefer_graph(&self) {
        let id = self.config.id;
        self.core
            .db
            .write(move |conn| repo::graph_sends::prefer(conn, id))
            .await
            .unwrap();
    }
}

fn accepted() -> Response {
    answer(202, "", "")
}

fn answer(status: u16, code: &str, message: &str) -> Response {
    let body = json!({ "error": { "code": code, "message": message } });
    Response { status, body }
}

/// The message a request carries.
fn mime(request: &Request) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(request.body.as_str().unwrap())
        .unwrap()
}

async fn asked(outlook: &Outlook) -> Vec<(i64, Vec<i64>)> {
    let requests = outlook.core.waiting_send_permissions().await.unwrap();
    let mut accounts = std::collections::BTreeMap::<i64, Vec<i64>>::new();
    for request in requests {
        accounts
            .entry(request.account_id)
            .or_default()
            .push(request.action_id);
    }
    accounts.into_iter().collect()
}

#[tokio::test]
async fn a_refused_smtp_sign_in_sends_the_same_message_through_graph() {
    let outlook = Outlook::new().await;
    let mut graph = outlook.graph(vec![accepted()]).await;
    let action = outlook.queue("Plans", "See you then.", None).await;
    assert_eq!(outlook.send_due().await.unwrap(), 1);

    let requests = graph.finish().await;
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1.0/me/sendMail");
    let headers = requests[0].headers.to_ascii_lowercase();
    assert!(headers.contains("content-type: text/plain"), "{headers}");
    // Byte for byte the app's own message, which the outbox keeps.
    let kept: String = outlook
        .core
        .db
        .read(|conn| {
            Ok(conn.query_row("SELECT raw_path FROM messages", [], |row| {
                row.get::<_, String>(0)
            })?)
        })
        .await
        .unwrap();
    let sent = mime(&requests[0]);
    assert_eq!(sent, std::fs::read(kept).unwrap());
    // Graph reads the recipients from the message, so Bcc stays in it.
    // IMAP can adopt exactly this local row even if Microsoft rewrites
    // Message-ID but preserves the submission marker.
    let marker = crate::mime::parse_header_block(&sent)
        .unwrap()
        .submission_id
        .unwrap();
    let account = outlook.config.id;
    outlook
        .core
        .db
        .write(move |conn| {
            let (id, folder): (i64, i64) =
                conn.query_row("SELECT id, folder_id FROM messages", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            let candidate =
                repo::messages::outgoing_sent_adoption_candidate(conn, account, folder, &marker)?
                    .unwrap();
            assert_eq!(candidate.id, id);
            repo::messages::set_uid_and_folder(conn, id, folder, Some(99))?;
            assert!(
                repo::messages::outgoing_sent_adoption_candidate(conn, account, folder, &marker)?
                    .is_none()
            );
            Ok(())
        })
        .await
        .unwrap();
    let text = String::from_utf8(sent).unwrap();
    assert!(text.contains("bob@fabrikam.example"), "{text}");
    assert!(text.contains("Subject: Plans"), "{text}");

    assert_eq!(outlook.state(action).await, "done");
    assert!(outlook.smtp.messages.lock().unwrap().is_empty());
    assert!(outlook.prefers_graph().await);
}

/// Exchange files the copy itself, so one from the app would be a second
/// one, even where the user chose that the app files Sent copies.
#[tokio::test]
async fn a_message_sent_through_graph_gets_no_sent_copy_from_the_app() {
    const APPENDS: &str = "SELECT COUNT(*) FROM pending_actions WHERE kind = 'append_sent'";
    let outlook =
        Outlook::with_settings(|settings| settings.sent_copy_policy = SentCopyPolicy::Client).await;
    let mut graph = outlook.graph(vec![accepted()]).await;
    let action = outlook.queue("Plans", "See you then.", None).await;
    outlook.send_due().await.unwrap();
    graph.finish().await;
    assert_eq!(outlook.state(action).await, "done");
    assert_eq!(outlook.count(APPENDS).await, 0);
    // The message is in Sent once, where the sync meets Exchange's copy.
    assert_eq!(
        outlook
            .count(
                "SELECT COUNT(*) FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE f.role = 'sent' AND m.is_draft = 0 AND m.message_id IS NOT NULL"
            )
            .await,
        1
    );

    // Over SMTP the same account's copy is the app's to file.
    let id = outlook.config.id;
    outlook
        .core
        .db
        .write(move |conn| repo::graph_sends::forget(conn, id))
        .await
        .unwrap();
    outlook.smtp.off.store(false, Ordering::SeqCst);
    outlook.queue("More plans", "See you then.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(outlook.count(APPENDS).await, 1);
}

#[tokio::test]
async fn an_account_that_sent_through_graph_starts_with_it() {
    let outlook = Outlook::new().await;
    let mut graph = outlook.graph(vec![accepted(), accepted()]).await;
    for subject in ["First", "Second"] {
        let action = outlook.queue(subject, "Hello.", None).await;
        outlook.send_due().await.unwrap();
        assert_eq!(outlook.state(action).await, "done");
    }
    assert_eq!(graph.finish().await.len(), 2);
    // Only the first message tried SMTP.
    assert_eq!(outlook.smtp.sign_ins(), 1);
}

#[tokio::test]
async fn a_refusal_by_graph_goes_back_to_smtp() {
    let outlook = Outlook::new().await;
    outlook.prefer_graph().await;
    outlook.smtp.off.store(false, Ordering::SeqCst);
    let mut graph = outlook
        .graph(vec![answer(403, "ErrorAccessDenied", "Access is denied.")])
        .await;
    let action = outlook.queue("Plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    graph.finish().await;
    assert_eq!(outlook.state(action).await, "done");
    assert_eq!(outlook.smtp.messages.lock().unwrap().len(), 1);
    // SMTP took it, so the next message starts there.
    assert!(!outlook.prefers_graph().await);
}

#[tokio::test]
async fn refusals_fail_the_message_and_say_why() {
    for (preferred, response, expected) in [
        (
            false,
            answer(403, "ErrorAccessDenied", "Access is denied."),
            "denied mailbox access",
        ),
        (
            true,
            answer(
                400,
                "ErrorInvalidRecipients",
                "At least one recipient isn't valid: not connected.",
            ),
            "Microsoft Graph refused the request (400",
        ),
        (
            false,
            answer(403, "ErrorSendAsDenied", "Not allowed to send as Megan."),
            "denied mailbox access",
        ),
    ] {
        let outlook = Outlook::new().await;
        if preferred {
            outlook.prefer_graph().await;
        }
        let mut graph = outlook.graph(vec![response]).await;
        let action = outlook.queue("Plans", "Hello.", None).await;
        outlook.send_due().await.unwrap();
        // One request only, also where the account starts with Graph.
        assert_eq!(graph.finish().await.len(), 1);
        let error = outlook.failure(action).await;
        assert!(error.contains(expected), "{error}");
        assert_eq!(outlook.prefers_graph().await, preferred);
    }
}

/// The message waits for the user, the notice is asked for once, and the
/// message goes out after the consent.
#[tokio::test]
async fn a_send_waits_for_permission_and_goes_out_once_it_is_given() {
    let outlook = Outlook::new().await;
    let first = outlook.queue("Plans", "Hello.", None).await;
    let second = outlook.queue("More plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();

    assert_eq!(
        asked(&outlook).await,
        [(outlook.config.id, vec![first, second])]
    );
    assert_eq!(outlook.smtp.sign_ins(), 2);
    for id in [first, second] {
        let (state, attempts, not_before, reason) = outlook.action(id).await;
        assert_eq!((state.as_str(), attempts), ("pending", 0));
        assert_eq!(not_before, Some(repo::actions::HELD));
        assert!(reason.unwrap().contains("needs permission"));
    }
    // Whoever waits for the message goes on waiting, and it isn't cancelled.
    let core = outlook.core.clone();
    let waiter = tokio::spawn(async move { core.wait_for_send(first).await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(!waiter.is_finished());

    let mut graph = outlook.graph(vec![accepted(), accepted()]).await;
    outlook
        .core
        .allow_sending_through_graph(outlook.config.id, SendPermission::Send, |_| {
            panic!("already allowed")
        })
        .await
        .unwrap();
    outlook.send_due().await.unwrap();
    assert_eq!(graph.finish().await.len(), 2);
    for id in [first, second] {
        assert_eq!(outlook.state(id).await, "done");
    }
    waiter.await.unwrap().unwrap();
    assert!(asked(&outlook).await.is_empty());
}

#[tokio::test]
async fn without_permission_the_draft_stays_and_a_scheduled_message_keeps_waiting() {
    let outlook = Outlook::new().await;
    let now = outlook.queue("Plans", "Hello.", None).await;
    let later = outlook
        .queue("Scheduled", "Hello.", Some(now_ms() + 3_600_000))
        .await;
    outlook.send_due().await.unwrap();
    outlook
        .core
        .decline_sending_through_graph(outlook.config.id, SendPermission::Send)
        .await
        .unwrap();

    let error = outlook.core.wait_for_send(now).await.unwrap_err();
    assert!(error.to_string().contains("needs permission"));
    assert_eq!(
        outlook
            .count("SELECT COUNT(*) FROM messages WHERE is_draft = 1")
            .await,
        2
    );
    // Scheduled shows it with the reason.
    let scheduled = outlook.core.scheduled_sends().await.unwrap();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].action_id, later);
    assert_eq!(scheduled[0].state, "pending");
    assert!(scheduled[0].error.is_some());

    // Send now reopens consent without releasing the hold.
    assert!(asked(&outlook).await.is_empty());
    let mut events = outlook.core.bus.subscribe();
    assert!(outlook.core.send_now(later).await.unwrap());
    assert_eq!(asked(&outlook).await, [(outlook.config.id, vec![later])]);
    assert!(matches!(
        events.try_recv(),
        Ok(CoreEvent::SendPermissionsChanged)
    ));
    assert_eq!(outlook.send_due().await.unwrap(), 0);

    // And it goes out with the permission, as any other message.
    let mut graph = outlook.graph(vec![accepted()]).await;
    outlook
        .core
        .allow_sending_through_graph(outlook.config.id, SendPermission::Send, |_| {
            panic!("already allowed")
        })
        .await
        .unwrap();
    outlook.send_due().await.unwrap();
    graph.finish().await;
    assert_eq!(outlook.state(later).await, "done");
    assert_eq!(outlook.state(now).await, "failed");
}

/// Permission taken back in the Microsoft account asks again.
#[tokio::test]
async fn a_withdrawn_permission_is_asked_for_again() {
    let outlook = Outlook::new().await;
    outlook.prefer_graph().await;
    let action = outlook.queue("Plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(asked(&outlook).await, [(outlook.config.id, vec![action])]);
    assert_eq!(outlook.smtp.sign_ins(), 1);
}

#[tokio::test]
async fn graph_s_rate_limit_holds_the_accounts_mail_as_long_as_it_says() {
    let outlook = Outlook::new().await;
    outlook.prefer_graph().await;
    let limited = answer(429, "ApplicationThrottled", "Too many requests.");
    let mut graph = outlook.graph(vec![limited]).await;
    let first = outlook.queue("Plans", "Hello.", None).await;
    let second = outlook.queue("More plans", "Hello.", None).await;
    let before = now_ms();
    let ran = outlook.send_due().await;
    assert!(matches!(ran, Err(CoreError::RateLimited { .. })), "{ran:?}");
    assert_eq!(graph.finish().await.len(), 1);
    for id in [first, second] {
        let (state, attempts, not_before, _) = outlook.action(id).await;
        assert_eq!((state.as_str(), attempts), ("pending", 0));
        let wait = not_before.unwrap() - before;
        assert!((37_000..67_000).contains(&wait), "{wait}");
    }
    assert_eq!(outlook.smtp.sign_ins(), 0);
}

#[tokio::test]
async fn a_server_error_or_missing_acknowledgement_never_retries() {
    for status in [0, 408, 500, 502, 503, 504] {
        let outlook = Outlook::new().await;
        outlook.prefer_graph().await;
        let response = answer(status, "UnknownError", "");
        let mut graph = outlook.graph(vec![response]).await;
        let action = outlook.queue("Plans", "Hello.", None).await;
        outlook.send_due().await.unwrap();
        graph.finish().await;
        let error = outlook.failure(action).await;
        assert!(error.contains("Check Sent"), "{error}");
        assert_eq!(
            outlook
                .count(
                    "SELECT COUNT(*) FROM pending_actions
                     WHERE id = (SELECT MAX(id) FROM pending_actions)
                       AND json_extract(payload, '$.uncertain') = 1"
                )
                .await,
            1
        );
        assert_eq!(outlook.smtp.sign_ins(), 0);
        assert_eq!(outlook.send_due().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn a_rejected_graph_token_is_renewed_once_without_replacing_the_imap_token() {
    let outlook = Outlook::new().await;
    outlook.prefer_graph().await;
    let mut graph = outlook
        .graph(vec![
            answer(401, "InvalidAuthenticationToken", "Expired."),
            accepted(),
        ])
        .await;
    let action = outlook.queue("Plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(graph.finish().await.len(), 2);
    assert_eq!(outlook.state(action).await, "done");
    assert_eq!(
        outlook
            .core
            .tokens
            .access_token(outlook.config.id, Provider::Microsoft)
            .await
            .unwrap(),
        "mail-token"
    );
    assert_eq!(outlook.smtp.sign_ins(), 0);
}

/// A message over Graph's direct limit with no detachable files asks for
/// no permission. Where SMTP works again it goes out.
#[tokio::test]
async fn a_message_over_four_megabytes_goes_only_over_smtp() {
    let outlook = Outlook::new().await;
    let body = "A line of a long report.\n".repeat(140_000);
    let action = outlook.queue("Report", &body, None).await;
    outlook.send_due().await.unwrap();
    let error = outlook.failure(action).await;
    for part in ["request limit", "by link"] {
        assert!(error.contains(part), "{error}");
    }
    assert!(asked(&outlook).await.is_empty());

    outlook.prefer_graph().await;
    outlook.smtp.off.store(false, Ordering::SeqCst);
    let action = outlook.queue("Report", &body, None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(outlook.state(action).await, "done");
    assert_eq!(outlook.smtp.messages.lock().unwrap().len(), 1);
}

/// Graph gets no request once the time to send the message ended, and the
/// request stops at that time, as an SMTP send does.
#[tokio::test]
async fn a_graph_send_keeps_to_the_deadline_of_the_message() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let token = format!("graph-deadline-{}", address.port());
    crate::graph::test_server::route(&token, format!("http://{address}"));
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    // It takes each request and never answers.
    let server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((tcp, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            held.push(tcp);
        }
    });
    let raw = b"Subject: Plans\r\n\r\nHello.\r\n";
    let outlook = Outlook::new().await;
    outlook.allow(Some(&token));
    let mail = || {
        Mail::for_submission(
            outlook.config.id,
            outlook.core.tokens.clone(),
            SendPermission::Send,
        )
    };
    let slow = || -> smtp::BeforeEnd {
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            Ok(())
        })
    };
    let sent = mail()
        .with_deadline(Some(now_ms() + 100))
        .send(raw, &slow)
        .await;
    assert!(matches!(sent, Err(CoreError::Network(_))), "{sent:?}");
    assert_eq!(connections.load(Ordering::SeqCst), 0);

    let started = std::time::Instant::now();
    let sent = mail()
        .with_deadline(Some(now_ms() + 500))
        .send(raw, &|| Box::pin(async { Ok(()) }))
        .await;
    assert!(matches!(sent, Err(CoreError::SendUncertain(_))), "{sent:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(connections.load(Ordering::SeqCst), 1);
    server.abort();
    crate::graph::test_server::unroute(&token);
}

/// Some accounts get another 5.7.139 with a good token. Any other 535 is
/// about the token, which a new sign-in fixes.
#[tokio::test]
async fn only_a_5_7_139_refusal_goes_to_graph() {
    let outlook = Outlook::new().await;
    *outlook.smtp.refusal.lock().unwrap() = "535 5.7.139 Authentication unsuccessful, the request did not meet the criteria to be authenticated successfully.".into();
    // The refused token is renewed once first.
    grant(&outlook.refresh_token, "", Some("new-mail-token"));
    let mut graph = outlook.graph(vec![accepted()]).await;
    let action = outlook.queue("Plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    graph.finish().await;
    assert_eq!(outlook.state(action).await, "done");
    assert_eq!(outlook.smtp.sign_ins(), 2);
}

#[tokio::test]
async fn other_accounts_and_shared_mailboxes_stay_with_smtp() {
    let outlook = Outlook::new().await;
    assert!(applies(&outlook.config));
    let mut shared = outlook.config.clone();
    shared.settings.connection.oauth_login_email = Some("alex@contoso.example".into());
    assert!(!applies(&shared));
    let mut password = outlook.config.clone();
    password.auth_kind = AuthKind::Password;
    assert!(!applies(&password));
    let mut gmail = outlook.config.clone();
    gmail.provider = Provider::Gmail;
    assert!(!applies(&gmail));
    for protocol in [
        MailProtocol::Pop3,
        MailProtocol::Exchange,
        MailProtocol::Graph,
        MailProtocol::Jmap,
    ] {
        let mut other = outlook.config.clone();
        other.mail_protocol = protocol;
        assert!(!applies(&other));
    }
}

/// Removing the account forgets how it sends, as a later one can get its id.
#[tokio::test]
async fn a_removed_account_leaves_no_choice_behind() {
    let outlook = Outlook::new().await;
    outlook.prefer_graph().await;
    let id = outlook.config.id;
    outlook
        .core
        .db
        .write(move |conn| repo::accounts::delete(conn, id))
        .await
        .unwrap();
    assert!(!outlook.prefers_graph().await);
}

/// A Graph that counts each connection and closes it at once. Each send that
/// the user allowed to go through Graph goes to it, and fails immediately.
struct GraphTrap {
    token: String,
    connections: Arc<AtomicUsize>,
    server: tokio::task::JoinHandle<()>,
}

impl GraphTrap {
    async fn start(outlook: &Outlook) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let token = format!("graph-trap-{}", address.port());
        crate::graph::test_server::route(&token, format!("http://{address}"));
        outlook.allow(Some(&token));
        let connections = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&connections);
        let server = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                drop(tcp);
            }
        });
        Self {
            token,
            connections,
            server,
        }
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for GraphTrap {
    fn drop(&mut self) {
        crate::graph::test_server::unroute(&self.token);
        self.server.abort();
    }
}

/// An account that SMTP accepts never goes to Graph, also where the
/// user allowed Graph, and never asks for the permission.
#[tokio::test]
async fn an_account_that_smtp_accepts_never_uses_graph() {
    let outlook = Outlook::new().await;
    outlook.smtp.off.store(false, Ordering::SeqCst);
    let trap = GraphTrap::start(&outlook).await;
    for subject in ["First", "Second"] {
        let action = outlook.queue(subject, "Hello.", None).await;
        outlook.send_due().await.unwrap();
        assert_eq!(outlook.state(action).await, "done");
    }
    assert_eq!(outlook.smtp.messages.lock().unwrap().len(), 2);
    assert_eq!(trap.connections(), 0);
    assert!(asked(&outlook).await.is_empty());
    assert!(!outlook.prefers_graph().await);
}

/// A Google account and a Microsoft account with a password get the
/// 5.7.139 refusal from SMTP. Their mail never goes to Graph, and the app
/// never asks for the Graph permission. The refusal is not tried again.
///
/// The trap can get a request only from the Google account. The password
/// account has no OAuth sign-in, thus no Graph token: for it, the question
/// and the choice of the account carry the claim.
#[tokio::test]
async fn google_and_password_accounts_never_use_graph() {
    for (provider, auth_kind) in [
        (Provider::Gmail, AuthKind::Oauth2),
        (Provider::Microsoft, AuthKind::Password),
    ] {
        let outlook = Outlook::with_account(provider, auth_kind, |_| {}).await;
        let trap = GraphTrap::start(&outlook).await;
        let action = outlook.queue("Plans", "Hello.", None).await;
        let _ = outlook.send_due().await;
        let (state, _, _, reason) = outlook.action(action).await;
        assert_ne!(state, "done", "{provider:?} {auth_kind:?}");
        assert!(
            reason.as_deref().unwrap_or_default().contains("5.7.139"),
            "{provider:?} {auth_kind:?}: {reason:?}"
        );
        assert!(outlook.smtp.messages.lock().unwrap().is_empty());
        assert_eq!(outlook.smtp.sign_ins(), 1, "{provider:?} {auth_kind:?}");
        assert_eq!(trap.connections(), 0, "{provider:?} {auth_kind:?}");
        assert!(
            asked(&outlook).await.is_empty(),
            "{provider:?} {auth_kind:?}"
        );
        assert!(!outlook.prefers_graph().await);
    }
}

/// QA: the whole way of a user. SMTP refuses, the message waits for the
/// permission, Allow sends it through Graph, and the next message goes to
/// Graph first. Later the permission goes away and SMTP works again: the
/// message goes over SMTP with no question, and the account is back on SMTP.
#[tokio::test]
async fn an_account_goes_to_graph_and_back_to_smtp() {
    let outlook = Outlook::new().await;
    let first = outlook.queue("Plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(asked(&outlook).await, [(outlook.config.id, vec![first])]);
    assert_eq!(outlook.state(first).await, "pending");

    let mut graph = outlook.graph(vec![accepted(), accepted()]).await;
    outlook
        .core
        .allow_sending_through_graph(outlook.config.id, SendPermission::Send, |_| {
            panic!("already allowed")
        })
        .await
        .unwrap();
    outlook.send_due().await.unwrap();
    assert_eq!(outlook.state(first).await, "done");
    assert!(outlook.prefers_graph().await);
    let sign_ins = outlook.smtp.sign_ins();

    let second = outlook.queue("More plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(outlook.state(second).await, "done");
    assert_eq!(graph.finish().await.len(), 2);
    assert_eq!(outlook.smtp.sign_ins(), sign_ins, "Graph goes first");
    assert!(outlook.smtp.messages.lock().unwrap().is_empty());

    // An administrator turns SMTP on, and the permission goes away.
    outlook.smtp.off.store(false, Ordering::SeqCst);
    outlook.allow(None);
    outlook
        .core
        .tokens
        .invalidate_rejected(outlook.config.id, &graph.token)
        .await;
    let third = outlook.queue("Last plans", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(outlook.state(third).await, "done");
    assert_eq!(outlook.smtp.messages.lock().unwrap().len(), 1);
    assert!(asked(&outlook).await.is_empty());
    assert!(!outlook.prefers_graph().await);

    // The next message starts with SMTP and Graph gets nothing.
    let trap = GraphTrap::start(&outlook).await;
    let fourth = outlook.queue("After", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(outlook.state(fourth).await, "done");
    assert_eq!(outlook.smtp.messages.lock().unwrap().len(), 2);
    assert_eq!(trap.connections(), 0);
}

/// On an account that sends through Graph and where SMTP is still off,
/// a message over 4 MB fails with the clear message. Graph gets no request
/// when the user allowed it, and the app asks for no permission when the
/// user did not allow it yet.
#[tokio::test]
async fn a_large_message_on_a_graph_account_fails_before_any_question() {
    let outlook = Outlook::new().await;
    outlook.prefer_graph().await;
    let trap = GraphTrap::start(&outlook).await;
    let body = "A line of a long report.\n".repeat(140_000);
    let too_large = |error: &str| {
        for part in ["request limit", "by link"] {
            assert!(error.contains(part), "{error}");
        }
    };

    // The user allowed Graph: the size check stops the send first.
    let allowed = outlook.queue("Report", &body, None).await;
    outlook.send_due().await.unwrap();
    too_large(&outlook.failure(allowed).await);
    assert_eq!(trap.connections(), 0);

    // The user did not allow Graph yet: the app asks nothing.
    outlook.allow(None);
    let waiting = outlook.queue("Report", &body, None).await;
    outlook.send_due().await.unwrap();
    too_large(&outlook.failure(waiting).await);
    assert!(asked(&outlook).await.is_empty());
    // The drafts stay for the user.
    assert_eq!(
        outlook
            .count("SELECT COUNT(*) FROM messages WHERE is_draft = 1")
            .await,
        2
    );
}

/// A later rejection can quote a sign-in error. It is never a signal to
/// retry delivery by another transport, even with Graph permission already granted.
#[tokio::test]
async fn only_auth_can_switch_transport() {
    for stage in ["RCPT", "DATA"] {
        let outlook = Outlook::new().await;
        outlook.smtp.off.store(false, Ordering::SeqCst);
        *outlook.smtp.reject_after_auth.lock().unwrap() = Some(stage);
        let trap = GraphTrap::start(&outlook).await;
        let action = outlook.queue(stage, "Hello.", None).await;
        let _ = outlook.send_due().await;
        assert_ne!(outlook.state(action).await, "done");
        assert_eq!(trap.connections(), 0);
        assert!(asked(&outlook).await.is_empty());
    }
    for reply in [
        "535 5.7.3 Authentication unsuccessful",
        "535 5.7.1390 Another policy",
        "535 5.7.3 quoted 5.7.139 error",
    ] {
        let outlook = Outlook::new().await;
        *outlook.smtp.refusal.lock().unwrap() = reply.into();
        grant(&outlook.refresh_token, "", Some("new-mail-token"));
        let trap = GraphTrap::start(&outlook).await;
        outlook.queue("No Graph", "Hello.", None).await;
        assert!(matches!(
            outlook.send_due().await,
            Err(CoreError::NeedsReauth)
        ));
        assert_eq!(outlook.smtp.sign_ins(), 2);
        assert_eq!(trap.connections(), 0);
        assert!(asked(&outlook).await.is_empty());
    }
}

/// A successful browser grant may arrive while another send is finishing
/// its failed token request. The late result must not pause either send.
#[tokio::test]
async fn an_approval_wins_over_a_stale_missing_grant() {
    let outlook = Outlook::new().await;
    let first = outlook.queue("First", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    let second = outlook.queue("Second", "Hello.", None).await;
    assert!(
        outlook
            .core
            .db
            .write(move |conn| repo::actions::try_claim(conn, second))
            .await
            .unwrap()
    );
    let mut graph = outlook.graph(vec![accepted(), accepted()]).await;
    outlook
        .core
        .allow_sending_through_graph(outlook.config.id, SendPermission::Send, |_| {
            panic!("already allowed")
        })
        .await
        .unwrap();
    pause(
        &outlook.core.sync_ctx(),
        outlook.config.id,
        second,
        SendPermission::Send,
    )
    .await
    .unwrap();
    assert!(asked(&outlook).await.is_empty());
    outlook.send_due().await.unwrap();
    assert_eq!(graph.finish().await.len(), 2);
    assert_eq!(outlook.state(first).await, "done");
    assert_eq!(outlook.state(second).await, "done");
}

/// The Sent copy is filed by Graph even when the IMAP account normally
/// appends a copy. A local error after acceptance cannot trigger a replay.
#[tokio::test]
async fn local_filing_failure_after_acceptance_is_uncertain() {
    let outlook = Outlook::new().await;
    let mut graph = outlook.graph(vec![accepted()]).await;
    let action = outlook.queue("Accepted", "Hello.", None).await;
    outlook.core.db.write(|conn| {
        conn.execute_batch("CREATE TRIGGER fail_sent BEFORE UPDATE OF is_draft ON messages
            WHEN OLD.is_draft = 1 AND NEW.is_draft = 0 BEGIN SELECT RAISE(ABORT, 'disk full'); END;")?;
        Ok(())
    }).await.unwrap();
    outlook.send_due().await.unwrap();
    assert_eq!(graph.finish().await.len(), 1);
    assert!(outlook.failure(action).await.contains("check Sent"));
    assert_eq!(outlook.send_due().await.unwrap(), 0);
    assert_eq!(outlook.smtp.sign_ins(), 1);
    assert!(outlook.prefers_graph().await);
}

async fn queue_large(outlook: &Outlook) -> i64 {
    let file = outlook._directory.path().join("report.bin");
    std::fs::write(&file, vec![0x34; 3 * 1024 * 1024 + 1]).unwrap();
    outlook
        .queue_with(
            "Report",
            "Attached.",
            None,
            vec![crate::models::DraftAttachmentIn {
                file_path: file.to_string_lossy().into_owned(),
                filename: "report.bin".into(),
                mime_type: None,
            }],
        )
        .await
}

#[tokio::test]
async fn upload_permission_is_separate_and_the_graph_draft_stays_out_of_imap_ids() {
    let outlook = Outlook::new().await;
    let account = outlook.config.id;
    let small = outlook.queue("Hello", "Hi", None).await;
    let large = queue_large(&outlook).await;
    outlook.send_due().await.unwrap();
    // The slice budget can end while the large MIME is being assembled.
    outlook.send_due().await.unwrap();
    let waiting = outlook.core.waiting_send_permissions().await.unwrap();
    assert_eq!(waiting.len(), 2);
    assert_eq!(waiting[0].permission, SendPermission::Send);
    assert_eq!(waiting[1].permission, SendPermission::Upload);
    let mut direct = outlook.graph(vec![accepted()]).await;
    outlook
        .core
        .allow_sending_through_graph(account, SendPermission::Send, |_| panic!("already allowed"))
        .await
        .unwrap();
    outlook.send_due().await.unwrap();
    assert_eq!(direct.finish().await.len(), 1);
    assert_eq!(outlook.state(small).await, "done");
    assert_eq!(outlook.state(large).await, "pending");
    assert_eq!(asked(&outlook).await, [(account, vec![large])]);

    let created = |body| Response { status: 201, body };
    let mut graph = MockGraph::start(vec![
        created(json!({"id":"temp","isDraft":true})),
        created(
            json!({"uploadUrl":"https://outlook.office.com/api/v2.0/session?authtoken=opaque"}),
        ),
        Response::json(json!({"nextExpectedRanges":["2097152"]})),
        created(json!({})),
        accepted(),
    ])
    .await;
    grant(
        &outlook.refresh_token,
        &SendPermission::Upload.scopes().join(" "),
        Some(&graph.token),
    );
    outlook
        .core
        .allow_sending_through_graph(account, SendPermission::Upload, |_| {
            panic!("already allowed")
        })
        .await
        .unwrap();
    outlook.send_due().await.unwrap();
    let requests = graph.finish().await;
    assert_eq!(requests[0].path, "/v1.0/me/messages");
    assert!(
        String::from_utf8(mime(&requests[0]))
            .unwrap()
            .contains("bob@fabrikam.example")
    );
    assert!(
        requests[1]
            .path
            .ends_with("/attachments/createUploadSession")
    );
    for part in &requests[2..4] {
        assert_eq!(part.method, "PUT");
        assert!(!part.headers.to_ascii_lowercase().contains("authorization:"));
    }
    assert_eq!(requests[4].path, "/v1.0/me/messages/temp/send");
    assert_eq!(outlook.state(large).await, "done");
    assert_eq!(
        outlook
            .count("SELECT COUNT(*) FROM messages WHERE ews_id IS NOT NULL")
            .await,
        0
    );
    assert_eq!(
        outlook
            .count("SELECT COUNT(*) FROM pending_actions WHERE kind = 'append_sent'")
            .await,
        0
    );
    assert_eq!(
        outlook
            .core
            .tokens
            .access_token(account, Provider::Microsoft)
            .await
            .unwrap(),
        "mail-token"
    );
}

#[tokio::test]
async fn two_rejected_tokens_fail_the_send_without_pausing_imap() {
    let outlook = Outlook::new().await;
    let unauthorized = || answer(401, "InvalidAuthenticationToken", "Expired.");
    let mut graph = outlook.graph(vec![unauthorized(), unauthorized()]).await;
    let action = outlook.queue("No grant", "Hello.", None).await;
    outlook.send_due().await.unwrap();
    assert_eq!(graph.finish().await.len(), 2);
    assert!(
        outlook
            .failure(action)
            .await
            .contains("rejected the Graph sign-in")
    );
    assert_eq!(outlook.smtp.sign_ins(), 1);
    assert!(asked(&outlook).await.is_empty());
    assert_eq!(
        outlook
            .core
            .tokens
            .access_token(outlook.config.id, Provider::Microsoft)
            .await
            .unwrap(),
        "mail-token"
    );
}

#[tokio::test]
async fn failed_attachment_upload_cleans_only_the_remote_draft() {
    let outlook = Outlook::new().await;
    let mut graph = MockGraph::start(vec![
        Response {
            status: 201,
            body: json!({"id":"temp","isDraft":true}),
        },
        answer(403, "ErrorAccessDenied", "Denied."),
        Response {
            status: 204,
            body: json!(null),
        },
    ])
    .await;
    grant(
        &outlook.refresh_token,
        &SendPermission::Upload.scopes().join(" "),
        Some(&graph.token),
    );
    let large = queue_large(&outlook).await;
    outlook.send_due().await.unwrap();
    assert!(
        outlook
            .failure(large)
            .await
            .contains("denied mailbox access")
    );
    let requests = graph.finish().await;
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].method, "DELETE");
    assert_eq!(
        requests[2].path,
        "/v1.0/me/mailFolders/drafts/messages/temp"
    );
    assert_eq!(
        outlook
            .count("SELECT COUNT(*) FROM messages WHERE is_draft = 1")
            .await,
        1
    );
    assert!(outlook.smtp.messages.lock().unwrap().is_empty());
    assert!(!outlook.prefers_graph().await);
}
