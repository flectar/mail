//! A Gmail draft moved to Trash, synced, and brought back with Undo, against
//! a local Gmail server.
//!
//! The account reaches Gmail through a proxy of its own, which is that server.
//! The test process trusts its certificate through SSL_CERT_FILE, which only
//! Linux and the BSDs honour. The verifier reads it once per process, so this
//! file keeps to one test.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot,
};
use flectar_mail_core::config::Paths;
use flectar_mail_core::models::{
    ActionKind, ActionTarget, MailGrouping, PerformActionArgs, SaveDraftArgs, View, now_ms,
};
use flectar_mail_core::net::proxy;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

const CERT: &str = include_str!("fixtures/tls/gmail.pem");
const KEY: &str = include_str!("fixtures/tls/server-key.pem");
const FIRST_HISTORY_ID: usize = 100;

/// The mailbox on Gmail: the labels of each message, whose id is also its
/// subject and its thread, and the messages that changed, in order.
#[derive(Default)]
struct Gmail {
    messages: BTreeMap<String, BTreeSet<String>>,
    history: Vec<String>,
}

impl Gmail {
    fn message(&self, id: &str) -> Value {
        json!({
            "id": id, "threadId": id, "labelIds": self.messages[id],
            "internalDate": now_ms().to_string(),
            "payload": {
                "mimeType": "text/plain",
                "headers": [
                    {"name": "Subject", "value": id},
                    {"name": "From", "value": "me@gmail.example"},
                ],
                "body": {"size": 5, "data": "SGVsbG8"},
            },
        })
    }

    fn history_id(&self) -> String {
        (FIRST_HISTORY_ID + self.history.len()).to_string()
    }

    /// The status and JSON of the answer to one request.
    fn answer(&mut self, method: &str, target: &str, body: &str) -> (u16, Value) {
        if target == "/token" {
            return (200, json!({"access_token": "access", "expires_in": 3600}));
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let path = path.strip_prefix("/gmail/v1/users/me/").unwrap_or(path);
        let parts = path.split('/').collect::<Vec<_>>();
        let answer = match (method, parts.as_slice()) {
            ("GET", ["profile"]) => json!({"historyId": self.history_id()}),
            ("GET", ["labels"]) => json!({
                "labels": (["INBOX", "SENT", "DRAFT", "TRASH", "SPAM"]
                    .map(|id| json!({"id": id, "name": id, "type": "system"})))
            }),
            ("GET", ["labels", _]) => json!({"messagesUnread": 0}),
            ("GET", ["settings", "sendAs"]) => json!({
                "sendAs": [
                    {"sendAsEmail": "me@gmail.example", "isPrimary": true, "isDefault": true}
                ]
            }),
            ("GET", ["settings", "vacation"]) => json!({}),
            ("GET", ["messages"]) => json!({
                "messages": self.messages.keys().map(|id| json!({"id": id})).collect::<Vec<_>>()
            }),
            ("GET", ["messages", id]) => self.message(id),
            ("GET", ["threads", id]) => json!({"id": id, "messages": [self.message(id)]}),
            ("GET", ["drafts"]) => json!({
                "drafts": self.messages.keys()
                    .map(|id| json!({"id": format!("draft-{id}"), "message": {"id": id}}))
                    .collect::<Vec<_>>()
            }),
            ("GET", ["history"]) => {
                let start = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("startHistoryId="))
                    .unwrap();
                let seen = start.parse::<usize>().unwrap() - FIRST_HISTORY_ID;
                let changed = self.history[seen..]
                    .iter()
                    .map(|id| json!({"messages": [{"id": id, "threadId": id}]}))
                    .collect::<Vec<_>>();
                json!({"history": changed, "historyId": self.history_id()})
            }
            // Gmail keeps the DRAFT label of a draft in Trash.
            ("POST", ["messages", id, "trash"]) => {
                self.change(id, &["TRASH"], &[]);
                json!({})
            }
            ("POST", ["messages", id, "untrash"]) => {
                self.change(id, &[], &["TRASH"]);
                json!({})
            }
            ("POST", ["messages", id, "modify"]) => {
                let body: Value = serde_json::from_str(body).unwrap();
                let labels = |key: &str| {
                    let labels = body[key].as_array().unwrap().iter();
                    labels.map(|id| id.as_str().unwrap()).collect::<Vec<_>>()
                };
                let (add, remove) = (labels("addLabelIds"), labels("removeLabelIds"));
                if add.contains(&"DRAFT") {
                    return (400, json!({"error": {"message": "Invalid label: DRAFT"}}));
                }
                self.change(id, &add, &remove);
                json!({})
            }
            _ => return (404, json!({"error": {"message": target}})),
        };
        (200, answer)
    }

    fn change(&mut self, id: &str, add: &[&str], remove: &[&str]) {
        let labels = self.messages.get_mut(id).unwrap();
        labels.extend(add.iter().map(|label| (*label).to_owned()));
        labels.retain(|label| !remove.contains(&label.as_str()));
        self.history.push(id.to_owned());
    }
}

/// The lines of an HTTP head, without the blank one, and its body.
async fn read_request(
    stream: &mut BufReader<impl AsyncRead + Unpin>,
) -> std::io::Result<(Vec<String>, String)> {
    let mut head = Vec::new();
    loop {
        let mut line = String::new();
        stream.read_line(&mut line).await?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        head.push(line.to_owned());
    }
    let length = head
        .iter()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.trim().parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    Ok((head, String::from_utf8(body).unwrap()))
}

/// Answer one request that comes through a tunnel, as from an HTTP proxy.
async fn serve(
    tcp: TcpStream,
    acceptor: TlsAcceptor,
    gmail: Arc<Mutex<Gmail>>,
) -> std::io::Result<()> {
    let mut tcp = BufReader::new(tcp);
    read_request(&mut tcp).await?;
    tcp.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    let mut tls = BufReader::new(acceptor.accept(tcp).await?);
    let (head, body) = read_request(&mut tls).await?;
    let Some((method, rest)) = head.first().and_then(|line| line.split_once(' ')) else {
        return Ok(());
    };
    let target = rest.split(' ').next().unwrap();
    let (status, kind, answer) = if target == "/batch/gmail/v1" {
        let mut parts = String::new();
        for line in body.lines().filter(|line| line.starts_with("GET ")) {
            let target = line.split(' ').nth(1).unwrap();
            let (status, answer) = gmail.lock().unwrap().answer("GET", target, "");
            parts += &format!(
                "--part\r\nContent-Type: application/http\r\n\r\n\
                 HTTP/1.1 {status} Status\r\nContent-Type: application/json\r\n\r\n{answer}\r\n"
            );
        }
        (
            200,
            "multipart/mixed; boundary=part",
            parts + "--part--\r\n",
        )
    } else {
        let (status, answer) = gmail.lock().unwrap().answer(method, target, &body);
        (status, "application/json", answer.to_string())
    };
    let head = format!(
        "HTTP/1.1 {status} Status\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        answer.len()
    );
    tls.write_all((head + &answer).as_bytes()).await?;
    tls.shutdown().await
}

/// Serve `gmail` on a port of this computer.
async fn start_gmail(gmail: Arc<Mutex<Gmail>>) -> u16 {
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
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::spawn(serve(tcp, acceptor.clone(), gmail.clone()));
        }
    });
    port
}

/// A Gmail account (1) that `port` serves, and an IMAP account (2).
async fn start_core(dir: &std::path::Path, port: u16) -> Core {
    let credentials = DevelopmentFileCredentialStore::new(dir.join("credentials.json"));
    let sign_in = json!({"version": 1, "refresh_token": "refresh", "client_id": "client"});
    credentials
        .store(1, Slot::OAuthBundle, &sign_in.to_string())
        .unwrap();
    let core = Core::start_mail_ui_with_credentials(Paths::for_tests(dir), Arc::new(credentials))
        .await
        .unwrap();
    core.db
        .write(|conn| {
            conn.execute_batch(
                "INSERT INTO accounts
                   (id,email,provider,auth_kind,username,incoming_host,incoming_port,smtp_host,smtp_port,created_at,mail_protocol,settings_json)
                 VALUES
                   (1,'me@gmail.example','gmail','oauth2','me','127.0.0.1',1,'127.0.0.1',1,0,'gmail','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}'),
                   (2,'me@work.example','generic','password','me','127.0.0.1',1,'127.0.0.1',1,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}');
                 INSERT INTO folders (account_id,path,role) VALUES (2,'Drafts','drafts');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
    let server = proxy::ManualProxy {
        kind: proxy::ProxyKind::Http,
        host: "127.0.0.1".into(),
        port,
        user: String::new(),
        bypass: String::new(),
    };
    let own = proxy::AccountOverride::Own(proxy::Manual::new(&server, None));
    proxy::set_account(1, Some(own));
    core.start_accounts_now().await;
    core
}

/// Check the Gmail account for mail, as its "Sync now" does.
async fn sync(core: &Core) {
    core.sync_accounts(Some(&[1])).await.unwrap();
}

/// The subjects in `view` of all accounts together, sorted.
async fn subjects(core: &Core, view: View) -> Vec<String> {
    let page = core.list_threads(view, None, None, None, None, (None, 10));
    let threads = page.await.unwrap().threads;
    let mut subjects = threads.into_iter().map(|t| t.subject).collect::<Vec<_>>();
    subjects.sort();
    subjects
}

/// Check what Drafts and Trash show, and the Drafts badges of both accounts.
async fn assert_shows(core: &Core, drafts: &[&str], trash: &[&str], badges: [i64; 2]) {
    assert_eq!(subjects(core, View::Drafts).await, drafts);
    assert_eq!(subjects(core, View::Trash).await, trash);
    for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
        let counts = core.mailbox_badge_counts(grouping).await.unwrap();
        let shown = [1, 2].map(|id| {
            let account = counts.iter().find(|count| count.account_id == id);
            account.map_or(0, |count| count.drafts)
        });
        assert_eq!(shown, badges, "{grouping:?}");
    }
}

#[test]
fn a_trashed_gmail_draft_stays_in_trash_until_undo() {
    let store = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/gmail.pem");
    // SAFETY: this file has one test, and no other thread runs yet.
    unsafe {
        std::env::set_var("SSL_CERT_FILE", store);
        std::env::remove_var("SSL_CERT_DIR");
    }
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        for id in ["holiday", "invoice"] {
            let labels = BTreeSet::from(["DRAFT".to_owned()]);
            gmail.lock().unwrap().messages.insert(id.into(), labels);
        }
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        core.save_draft(SaveDraftArgs {
            draft_id: None,
            account_id: 2,
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "report".into(),
            body_text: "Numbers".into(),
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
        sync(&core).await;
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        let drafts = core.list_threads(View::Drafts, None, None, None, None, (None, 10));
        let drafts = drafts.await.unwrap().threads;
        let invoice = drafts.iter().find(|t| t.subject == "invoice").unwrap().id;
        let trashed = core
            .perform_action(PerformActionArgs {
                kind: ActionKind::Trash,
                target: ActionTarget::Threads(vec![invoice]),
                params: None,
            })
            .await
            .unwrap();
        sync(&core).await;
        let labels = |id: &str| Vec::from_iter(gmail.lock().unwrap().messages[id].clone());
        assert_eq!(labels("invoice"), ["DRAFT", "TRASH"]);
        assert_shows(&core, &["holiday", "report"], &["invoice"], [1, 1]).await;

        assert!(core.undo_actions(trashed.action_ids).await.unwrap());
        sync(&core).await;
        assert_eq!(labels("invoice"), ["DRAFT"]);
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;

        // Another app changes the draft, so a later sync reads it again.
        gmail.lock().unwrap().change("invoice", &["STARRED"], &[]);
        sync(&core).await;
        assert_shows(&core, &["holiday", "invoice", "report"], &[], [2, 1]).await;
    });
}
