//! A local Gmail server for tests, and an account that uses it.
//!
//! The server answers as Google's reference says Gmail does, and where it says
//! nothing, as the client can least count on.
//!
//! The account reaches Gmail through a proxy of its own, which is that server.
//! The test process trusts its certificate through SSL_CERT_FILE, which only
//! Linux and the BSDs honour. The verifier reads it once per process, so a file
//! that uses this module keeps to one test.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use flectar_mail_core::Core;
use flectar_mail_core::accounts::credentials::{
    CredentialStore, DevelopmentFileCredentialStore, Slot,
};
use flectar_mail_core::config::Paths;
use flectar_mail_core::models::{View, now_ms};
use flectar_mail_core::net::proxy;
use mail_parser::{Message, MimeHeaders};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

const CERT: &str = include_str!("../fixtures/tls/gmail.pem");
const KEY: &str = include_str!("../fixtures/tls/server-key.pem");
const FIRST_HISTORY_ID: usize = 100;

/// Trust the certificate of the local server.
pub fn trust_server() {
    let store = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/tls/gmail.pem");
    // SAFETY: the process has one test, and no other thread runs yet.
    unsafe {
        std::env::set_var("SSL_CERT_FILE", store);
        std::env::remove_var("SSL_CERT_DIR");
    }
}

pub struct Draft {
    /// The id of its message, which each save replaces with a new one.
    pub message: String,
    /// The id of its thread: its own id, or the thread of the message that a
    /// reply answers.
    thread: String,
    pub mime: String,
    pub labels: BTreeSet<String>,
}

impl Draft {
    fn unsent(&self) -> bool {
        self.labels.contains("DRAFT")
    }
}

/// The drafts on Gmail, the messages sent from them and the mail delivered to
/// the Inbox, by id, which is also the id of their thread unless a reply put
/// them in another one; the threads that changed, in order; the changes the
/// account asked for; each request, as its method and target; a draft that
/// another app discards right after the account next reads it; and how many
/// changes a page of the history holds, when not all of them.
#[derive(Default)]
pub struct Gmail {
    pub drafts: BTreeMap<String, Draft>,
    history: Vec<String>,
    /// The records that say what changed, labels or a deletion, by their
    /// places in the history.
    records: BTreeMap<usize, Value>,
    pub calls: Vec<String>,
    pub requests: Vec<String>,
    pub discarding: Option<String>,
    pub history_page: Option<usize>,
    /// Gmail says that the account sent too many requests, and names no
    /// time to wait: the account chooses its wait.
    pub limited: bool,
    /// Gmail changes no labels, and answers each request to with this status:
    /// 400 as for a change it refuses, or that of a server error.
    pub refusing: Option<u16>,
    /// Gmail takes no draft, and answers each with 400.
    pub refusing_drafts: bool,
    /// The search doesn't know the messages by their Message-ID yet.
    pub search_behind: bool,
    /// Gmail refuses the access token, as it does after the user took back
    /// the grant.
    pub unauthorized: bool,
    /// The next request whose path ends like this meets a server error.
    pub failing: Option<&'static str>,
    /// The labels the user made, by id, which is also their name.
    pub user_labels: Vec<&'static str>,
    /// Signal when the next draft upload arrives and wait for permission to finish it.
    pub hold_upload: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
    /// A thread whose next read in the full format gets its answer as the
    /// thread is at that time, but only after the test releases it: a slow
    /// answer of Gmail.
    pub held: Option<Held>,
    /// The next change whose path ends like this is made at once, but its
    /// answer comes late: signal that it is made and wait for permission. A
    /// permission that is dropped ends the connection without an answer.
    pub late_answer: Option<(&'static str, oneshot::Sender<()>, oneshot::Receiver<()>)>,
    /// Requests whose path has this part find nothing.
    pub gone: Option<&'static str>,
    /// Signal when the next read of the history arrives and wait for
    /// permission to answer it.
    pub hold_history: Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>,
}

/// See [`Gmail::held`]. Only some tests hold a read.
#[allow(dead_code)]
pub struct Held {
    pub thread: String,
    pub release: Arc<tokio::sync::Notify>,
}

impl Gmail {
    /// Write draft `id`. As drafts.update does, this replaces its message with
    /// a new one. Google doesn't say whether the new message stays in Trash,
    /// so here it does.
    pub fn write(&mut self, id: &str, mime: &str) {
        let old = self.drafts.get(id);
        let thread = old.map_or(id, |draft| &draft.thread).to_owned();
        self.write_in(id, &thread, mime);
    }

    /// Write draft `id` in thread `thread`.
    fn write_in(&mut self, id: &str, thread: &str, mime: &str) {
        let mut labels = BTreeSet::from(["DRAFT".to_owned()]);
        let old = self.drafts.get(id);
        if old.is_some_and(|draft| draft.labels.contains("TRASH")) {
            labels.insert("TRASH".to_owned());
        }
        self.history.push(thread.to_owned());
        let draft = Draft {
            message: format!("{id}-{}", self.history.len()),
            thread: thread.to_owned(),
            mime: mime.to_owned(),
            labels,
        };
        self.drafts.insert(id.to_owned(), draft);
    }

    /// Reply `id` comes into the Inbox, in the thread of draft `thread`.
    #[allow(dead_code)] // Not every test that uses this module gets one.
    pub fn receive(&mut self, id: &str, thread: &str, mime: &str) {
        self.history.push(thread.to_owned());
        let reply = Draft {
            message: format!("{id}-received"),
            thread: thread.to_owned(),
            mime: mime.to_owned(),
            labels: BTreeSet::from(["INBOX".to_owned(), "UNREAD".to_owned()]),
        };
        self.drafts.insert(id.to_owned(), reply);
    }

    /// Mail `id` comes into the Inbox and starts a conversation, which has the
    /// id of its first message on Gmail.
    #[allow(dead_code)] // Not every test that uses this module gets one.
    pub fn start(&mut self, id: &str, mime: &str) {
        self.receive(id, id, mime);
        self.drafts.get_mut(id).unwrap().message = id.to_owned();
    }

    /// Draft `id` is a reply in `thread`. Gives the id of its message.
    #[allow(dead_code)] // Not every test that uses this module has one.
    pub fn reply_in(&mut self, id: &str, thread: &str) -> String {
        let draft = self.drafts.get_mut(id).unwrap();
        draft.thread = thread.to_owned();
        draft.message.clone()
    }

    /// The id for a new draft: its subject, numbered when a draft has that.
    fn new_id(&self, mime: &str) -> String {
        let mail = mail_parser::MessageParser::default().parse(mime).unwrap();
        let subject = mail.subject().unwrap();
        let numbered = (2..).map(|n| format!("{subject}{n}"));
        let mut ids = std::iter::once(subject.to_owned()).chain(numbered);
        ids.find(|id| !self.drafts.contains_key(id)).unwrap()
    }

    /// The draft that has `message` now.
    fn draft_of(&self, message: &str) -> Option<String> {
        let mut drafts = self.drafts.iter();
        let found = drafts.find(|(_, draft)| draft.message == message);
        found.map(|(id, _)| id.clone())
    }

    /// The message of draft `id`. In the `full` format, its parts are those
    /// of its MIME, as Gmail gives them.
    fn message(&self, id: &str, full: bool) -> Value {
        let draft = &self.drafts[id];
        let mail = mail_parser::MessageParser::default()
            .parse(&draft.mime)
            .unwrap();
        let payload = if full {
            part(&mail, 0, "", &mut Vec::new())
        } else {
            let headers = mail
                .headers_raw()
                .map(|(name, value)| json!({"name": name, "value": value.trim()}))
                .collect::<Vec<_>>();
            // An encrypted message has no text part.
            let text = mail.body_text(0).unwrap_or_default();
            json!({
                "mimeType": "text/plain",
                "headers": headers,
                "body": {"size": text.len(), "data": URL_SAFE_NO_PAD.encode(text.as_bytes())},
            })
        };
        json!({
            "id": draft.message, "threadId": draft.thread, "labelIds": draft.labels,
            "internalDate": now_ms().to_string(),
            "payload": payload,
        })
    }

    /// The file `attachment` of draft `id`.
    fn file(&self, id: &str, attachment: &str) -> Option<Vec<u8>> {
        let mime = &self.drafts[id].mime;
        let mail = mail_parser::MessageParser::default().parse(mime).unwrap();
        let mut files = Vec::new();
        part(&mail, 0, "", &mut files);
        files
            .into_iter()
            .find_map(|(name, bytes)| (name == attachment).then_some(bytes))
    }

    /// The messages a list with `query` shows, with their ids, or only the
    /// drafts. Gmail leaves out those in Spam and Trash unless the list asks
    /// for them.
    fn listed(&self, query: &str, drafts: bool) -> impl Iterator<Item = (&String, &Draft)> {
        let all = query.split('&').any(|pair| pair == "includeSpamTrash=true");
        self.drafts.iter().filter(move |(_, draft)| {
            (all || !(draft.labels.contains("SPAM") || draft.labels.contains("TRASH")))
                && (!drafts || draft.unsent())
        })
    }

    /// If a message is in thread `thread`.
    fn has_thread(&self, thread: &str) -> bool {
        self.drafts.values().any(|draft| draft.thread == thread)
    }

    /// The release of the read of `target`, when the test holds it, as
    /// [`Gmail::held`] says.
    fn hold(&mut self, method: &str, target: &str) -> Option<Arc<tokio::sync::Notify>> {
        let (path, query) = target.split_once('?')?;
        let thread = path.strip_prefix("/gmail/v1/users/me/threads/")?;
        if method != "GET" || query.contains("format=metadata") {
            return None;
        }
        let held = self.held.take_if(|held| held.thread == thread)?;
        Some(held.release)
    }

    fn history_id(&self) -> String {
        (FIRST_HISTORY_ID + self.history.len()).to_string()
    }

    /// The status and JSON of the answer to one request.
    fn answer(
        &mut self,
        method: &str,
        target: &str,
        content_type: &str,
        body: &str,
    ) -> (u16, Value) {
        self.requests.push(format!("{method} {target}"));
        if target == "/token" {
            return (200, json!({"access_token": "access", "expires_in": 3600}));
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if self.unauthorized {
            let message = "Request had invalid authentication credentials.";
            return (401, json!({"error": {"code": 401, "message": message}}));
        }
        if let Some(status) = self.refusing
            && ["/modify", "/batchModify", "/trash", "/untrash"]
                .iter()
                .any(|change| path.ends_with(change))
        {
            return (
                status,
                json!({"error": {"code": status, "message": "Invalid label"}}),
            );
        }
        if self.limited {
            let message = "User-rate limit exceeded.";
            let reason = json!([{"reason": "userRateLimitExceeded"}]);
            return (
                429,
                json!({"error": {"message": message, "errors": reason}}),
            );
        }
        if self.failing.take_if(|end| path.ends_with(*end)).is_some() {
            return (
                500,
                json!({"error": {"code": 500, "message": "Backend Error"}}),
            );
        }
        let upload = path.strip_prefix("/upload/gmail/v1/users/me/");
        let path = upload
            .or_else(|| path.strip_prefix("/gmail/v1/users/me/"))
            .unwrap_or(path);
        let parts = path.split('/').collect::<Vec<_>>();
        let missing = (404, json!({"error": {"code": 404, "message": target}}));
        let draft_write = matches!(
            (method, parts.as_slice()),
            ("POST", ["drafts"]) | ("PUT", ["drafts", _])
        );
        if self.gone.is_some_and(|part| path.contains(part)) {
            return missing;
        }
        if draft_write != upload.is_some() || (draft_write && query != "uploadType=multipart") {
            return missing;
        }
        if draft_write && self.refusing_drafts {
            return (
                400,
                json!({"error": {"code": 400, "message": "Invalid draft"}}),
            );
        }
        // A request names a message by its id, which a new version changes.
        let full = query.split('&').any(|pair| pair == "format=full");
        let draft = match parts.as_slice() {
            ["messages", "batchDelete" | "batchModify"] => String::new(),
            ["messages", message, ..] => match self.draft_of(message) {
                Some(id) => id,
                None => return missing,
            },
            ["drafts", "send"] => String::new(),
            // A draft that went out is a draft no more.
            ["drafts", id] if !self.drafts.get(*id).is_some_and(Draft::unsent) => return missing,
            ["threads", id] if !self.has_thread(id) => return missing,
            ["threads" | "drafts", id] => (*id).to_owned(),
            _ => String::new(),
        };
        let answer = match (method, parts.as_slice()) {
            ("GET", ["profile"]) => json!({"historyId": self.history_id()}),
            ("GET", ["labels"]) => {
                let system = ["INBOX", "SENT", "DRAFT", "TRASH", "SPAM"]
                    .map(|id| json!({"id": id, "name": id, "type": "system"}));
                let user = self.user_labels.iter();
                let user = user.map(|id| json!({"id": id, "name": id, "type": "user"}));
                json!({"labels": system.into_iter().chain(user).collect::<Vec<_>>()})
            }
            ("GET", ["labels", _]) => json!({"messagesUnread": 0}),
            ("GET", ["settings", "sendAs"]) => json!({
                "sendAs": [
                    {"sendAsEmail": "me@gmail.example", "isPrimary": true, "isDefault": true}
                ]
            }),
            ("GET", ["settings", "sendAs", _]) => json!({
                "sendAsEmail": "me@gmail.example", "isPrimary": true
            }),
            ("GET", ["settings", "vacation"]) => json!({}),
            // As on Gmail, a query for a Message-ID gives only its messages.
            // The messages in Trash alone, as emptying it asks for them.
            ("GET", ["messages"]) if query.starts_with("labelIds=TRASH&") => json!({
                "messages": self.drafts.values()
                    .filter(|draft| draft.labels.contains("TRASH"))
                    .map(|draft| json!({"id": draft.message, "threadId": draft.thread}))
                    .collect::<Vec<_>>()
            }),
            ("GET", ["messages"]) => {
                let message_id = query
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("q="))
                    .map(decode)
                    .and_then(|q| q.strip_prefix("rfc822msgid:").map(str::to_owned));
                let message_id = message_id.map(|id| id.trim_matches(['<', '>']).to_owned());
                let found = self.listed(query, false).filter(|(_, draft)| {
                    message_id.as_ref().is_none_or(|wanted| {
                        if self.search_behind {
                            return false;
                        }
                        let mail = mail_parser::MessageParser::default().parse(&draft.mime);
                        mail.and_then(|mail| mail.message_id().map(str::to_owned))
                            .is_some_and(|id| id == *wanted)
                    })
                });
                json!({
                    "messages": found
                        .map(|(_, draft)| json!({"id": draft.message, "threadId": draft.thread}))
                        .collect::<Vec<_>>()
                })
            }
            ("GET", ["messages", _]) if query == "format=raw" => {
                let found = &self.drafts[&draft];
                json!({"id": found.message, "raw": URL_SAFE_NO_PAD.encode(&found.mime)})
            }
            ("GET", ["messages", _]) => self.message(&draft, full),
            ("GET", ["messages", _, "attachments", attachment]) => {
                match self.file(&draft, attachment) {
                    Some(bytes) => json!({
                        "size": bytes.len(), "data": URL_SAFE_NO_PAD.encode(bytes),
                    }),
                    None => return missing,
                }
            }
            ("GET", ["threads", thread]) => {
                let messages = self
                    .drafts
                    .iter()
                    .filter(|(_, draft)| draft.thread == *thread);
                let messages = messages.map(|(id, _)| self.message(id, full));
                json!({"id": thread, "messages": messages.collect::<Vec<_>>()})
            }
            ("GET", ["drafts"]) => json!({
                "drafts": self.listed(query, true)
                    .map(|(id, draft)| json!({"id": id, "message": {"id": draft.message}}))
                    .collect::<Vec<_>>()
            }),
            ("GET", ["drafts", _]) => {
                let found = &self.drafts[&draft];
                let message = json!({
                    "id": found.message, "threadId": found.thread, "labelIds": found.labels,
                });
                if self.discarding.take_if(|id| *id == draft).is_some() {
                    let thread = self.drafts.remove(&draft).unwrap().thread;
                    self.history.push(thread);
                }
                json!({"id": draft, "message": message})
            }
            ("POST", ["drafts"]) | ("PUT", ["drafts", _]) => {
                let Some((metadata, mime)) = draft_parts(content_type, body) else {
                    return (
                        400,
                        json!({"error": {"code": 400, "message": "Invalid draft upload"}}),
                    );
                };
                let (call, id) = match method {
                    "PUT" => ("update", draft),
                    _ => ("create", self.new_id(mime)),
                };
                self.calls.push(format!("{call} {id}"));
                // A new draft joins the thread it names, as a reply does.
                let thread = metadata["message"]["threadId"].as_str();
                match thread.filter(|thread| call == "create" && self.has_thread(thread)) {
                    Some(thread) => self.write_in(&id, thread, mime),
                    None => self.write(&id, mime),
                }
                let draft = &self.drafts[&id];
                json!({
                    "id": id,
                    "message": {
                        "id": draft.message, "threadId": draft.thread, "labelIds": draft.labels,
                    },
                })
            }
            ("DELETE", ["drafts", _]) => {
                self.delete(&draft);
                Value::Null
            }
            // drafts.send sends a draft as a new message. Google doesn't say
            // whether one in Trash leaves its sent copy there, so here it does.
            ("POST", ["drafts", "send"]) => {
                let body: Value = serde_json::from_str(body).unwrap();
                let id = body["id"].as_str().unwrap().to_owned();
                let Some(draft) = self.drafts.get_mut(&id) else {
                    return missing;
                };
                draft.message = format!("{id}-sent");
                draft.labels.remove("DRAFT");
                draft.labels.insert("SENT".to_owned());
                let sent = json!({
                    "id": draft.message, "threadId": draft.thread, "labelIds": draft.labels,
                });
                self.history.push(draft.thread.clone());
                self.calls.push(format!("send {id}"));
                sent
            }
            // A page token is the place in the history where its page
            // starts. Google's reference says the history has more as long
            // as a page comes with one, and nothing of how full a page is,
            // so a full page here always comes with one.
            ("GET", ["history"]) => {
                let asked = |name: &str| query.split('&').find_map(|pair| pair.strip_prefix(name));
                let start = asked("startHistoryId=").unwrap();
                let seen = start.parse::<usize>().unwrap() - FIRST_HISTORY_ID;
                let from = asked("pageToken=").map_or(seen, |token| token.parse().unwrap());
                let page = self.history_page.unwrap_or(usize::MAX);
                let changed = self.history.iter().enumerate();
                let changed = changed
                    .skip(from)
                    .take(page)
                    .map(|(at, id)| {
                        if let Some(record) = self.records.get(&at) {
                            return record.clone();
                        }
                        let draft = self.drafts.get(id);
                        let thread = draft.map_or(id, |draft| &draft.thread);
                        json!({"messages": [{"id": id, "threadId": thread}]})
                    })
                    .collect::<Vec<_>>();
                let mut answer = json!({"historyId": self.history_id()});
                if changed.len() == page {
                    answer["nextPageToken"] = json!((from + page).to_string());
                }
                answer["history"] = json!(changed);
                answer
            }
            ("POST", ["messages", "batchDelete"]) => {
                let body: Value = serde_json::from_str(body).unwrap();
                for message in body["ids"].as_array().unwrap() {
                    let id = self.draft_of(message.as_str().unwrap()).unwrap();
                    self.delete(&id);
                }
                Value::Null
            }
            ("DELETE", ["messages", _]) => {
                self.delete(&draft);
                Value::Null
            }
            // Google doesn't say what this does when a message is gone or
            // takes no labels, so here it changes none.
            ("POST", ["messages", "batchModify"]) => {
                let asked: Value = serde_json::from_str(body).unwrap();
                let messages = asked["ids"].as_array().unwrap().iter();
                let messages = messages.map(|id| self.draft_of(id.as_str().unwrap()));
                let Some(messages) = messages.collect::<Option<Vec<_>>>() else {
                    return missing;
                };
                self.calls.push(format!("modify {}", messages.join(" ")));
                if messages.iter().any(|id| self.drafts[id].unsent())
                    || !self.relabel(&messages, body)
                {
                    return invalid_label();
                }
                Value::Null
            }
            // Gmail keeps the DRAFT label of a draft in Trash.
            ("POST", ["messages", _, "trash"]) => {
                self.calls.push(format!("trash {draft}"));
                self.change(&draft, &["TRASH"], &[]);
                self.message(&draft, false)
            }
            ("POST", ["messages", _, "untrash"]) => {
                self.calls.push(format!("untrash {draft}"));
                self.change(&draft, &[], &["TRASH"]);
                self.message(&draft, false)
            }
            // "You can't apply labels to draft messages", Google's labels
            // guide says, and nothing says a client may take one off.
            ("POST", ["messages", _, "modify"]) => {
                self.calls.push(format!("modify {draft}"));
                if self.drafts[&draft].unsent() || !self.relabel(std::slice::from_ref(&draft), body)
                {
                    return invalid_label();
                }
                self.message(&draft, false)
            }
            // This one reaches "any messages that belong to the thread".
            ("POST", ["threads", thread, "untrash"]) => {
                let messages = self.drafts.iter();
                let messages = messages
                    .filter(|(_, draft)| draft.thread == *thread)
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                if messages.is_empty() {
                    return missing;
                }
                self.calls.push(format!("untrash thread {thread}"));
                for id in &messages {
                    self.change(id, &[], &["TRASH"]);
                }
                json!({"id": thread})
            }
            // A change to a thread reaches each of its messages. Google
            // doesn't say what it does to a draft among them, so here nothing.
            ("POST", ["threads", thread, change @ ("modify" | "trash")]) => {
                let messages = self.drafts.iter();
                let messages = messages
                    .filter(|(_, draft)| draft.thread == *thread)
                    .filter(|(_, draft)| *change == "trash" || !draft.unsent())
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                if messages.is_empty() {
                    return missing;
                }
                self.calls.push(format!("{change} thread {thread}"));
                if *change == "trash" {
                    for id in &messages {
                        self.change(id, &["TRASH"], &[]);
                    }
                } else if !self.relabel(&messages, body) {
                    return invalid_label();
                }
                json!({"id": thread})
            }
            _ => {
                if method != "GET" {
                    self.calls.push(format!("{method} {path}"));
                }
                return missing;
            }
        };
        (200, answer)
    }

    /// Change the labels of `messages` as the request `body` asks, and only
    /// those: a label it adds takes no other one off. Google's labels guide
    /// says that SENT and DRAFT can't be applied, so a request to add one
    /// changes nothing, and this gives false, as for one without labels.
    fn relabel(&mut self, messages: &[String], body: &str) -> bool {
        let body: Value = serde_json::from_str(body).unwrap();
        let labels = |key: &str| {
            let labels = body[key].as_array().into_iter().flatten();
            labels
                .map(|label| label.as_str().unwrap())
                .collect::<Vec<_>>()
        };
        let (add, remove) = (labels("addLabelIds"), labels("removeLabelIds"));
        if add.iter().any(|label| ["SENT", "DRAFT"].contains(label))
            || (add.is_empty() && remove.is_empty())
        {
            return false;
        }
        for id in messages {
            self.change(id, &add, &remove);
        }
        true
    }

    /// The account deletes message `id` for good.
    fn delete(&mut self, id: &str) {
        self.calls.push(format!("delete {id}"));
        let draft = self.drafts.remove(id).unwrap();
        let message = json!({"id": draft.message, "threadId": draft.thread});
        let record = json!({"messagesDeleted": [{"message": message}]});
        self.records.insert(self.history.len(), record);
        self.history.push(id.to_owned());
    }

    pub fn change(&mut self, id: &str, add: &[&str], remove: &[&str]) {
        let draft = self.drafts.get_mut(id).unwrap();
        let before = draft.labels.clone();
        let labels = &mut draft.labels;
        labels.extend(add.iter().map(|label| (*label).to_owned()));
        labels.retain(|label| !remove.contains(&label.as_str()));
        // Google's reference promises the two ids of the message. Gmail gives
        // the labels it has after the change as well.
        let message = json!({
            "id": draft.message, "threadId": draft.thread, "labelIds": draft.labels,
        });
        let mut record = serde_json::Map::new();
        for (kind, changed) in [
            ("labelsAdded", draft.labels.difference(&before)),
            ("labelsRemoved", before.difference(&draft.labels)),
        ] {
            let changed = changed.collect::<Vec<_>>();
            if !changed.is_empty() {
                let changed = json!([{"message": message, "labelIds": changed}]);
                record.insert(kind.to_owned(), changed);
            }
        }
        if !record.is_empty() {
            self.records.insert(self.history.len(), record.into());
        }
        self.history.push(draft.thread.clone());
    }
}

/// The answer to a change of labels that Gmail refuses.
fn invalid_label() -> (u16, Value) {
    let error = json!({
        "code": 400, "message": "Invalid label", "status": "INVALID_ARGUMENT",
        "errors": [{"domain": "global", "reason": "invalidArgument"}],
    });
    (400, json!({ "error": error }))
}

/// A value of a URL query, decoded.
fn decode(value: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = value.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        match byte {
            b'+' => bytes.push(b' '),
            b'%' if rest.len() >= 2 => {
                let hex = std::str::from_utf8(&rest[..2]).unwrap();
                bytes.push(u8::from_str_radix(hex, 16).unwrap());
                rest = &rest[2..];
            }
            _ => bytes.push(byte),
        }
    }
    String::from_utf8(bytes).unwrap()
}

/// Part `id` of `mail`, numbered `part_id`, as Gmail's full format gives it:
/// text comes inline, and each file is an attachment to download. The files
/// go into `files`, by their attachment ids.
fn part(mail: &Message, id: u32, part_id: &str, files: &mut Vec<(String, Vec<u8>)>) -> Value {
    let part = &mail.parts[id as usize];
    let raw = mail.raw_message();
    let head = &raw[part.raw_header_offset() as usize..part.raw_body_offset() as usize];
    let mut headers = Vec::<(String, String)>::new();
    for line in String::from_utf8_lossy(head).lines() {
        if line.starts_with([' ', '\t']) {
            if let Some((_, value)) = headers.last_mut() {
                value.push(' ');
                value.push_str(line.trim());
            }
        } else if let Some((name, value)) = line.split_once(':') {
            headers.push((name.to_owned(), value.trim().to_owned()));
        }
    }
    let mime_type = part.content_type().map_or("text/plain".to_owned(), |kind| {
        let subtype = kind.subtype().unwrap_or_default();
        format!("{}/{subtype}", kind.ctype()).to_ascii_lowercase()
    });
    let filename = part.attachment_name().unwrap_or_default();
    let mut value = json!({
        "partId": part_id, "mimeType": mime_type, "filename": filename,
        "headers": headers.iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect::<Vec<_>>(),
    });
    let bytes = part.contents();
    if let Some(children) = part.sub_parts() {
        let children = children.iter().enumerate().map(|(index, child)| {
            let child_id = match part_id {
                "" => index.to_string(),
                _ => format!("{part_id}.{index}"),
            };
            self::part(mail, *child, &child_id, files)
        });
        value["parts"] = children.collect();
        value["body"] = json!({"size": 0});
    } else if filename.is_empty() {
        value["body"] = json!({"size": bytes.len(), "data": URL_SAFE_NO_PAD.encode(bytes)});
    } else {
        let attachment = format!("file-{part_id}");
        value["body"] = json!({"size": bytes.len(), "attachmentId": attachment});
        files.push((attachment, bytes.to_vec()));
    }
    value
}

/// The metadata and the MIME of a draft upload. Remove only the multipart
/// framing, including the CRLF before the closing boundary.
fn draft_parts<'a>(content_type: &str, body: &'a str) -> Option<(Value, &'a str)> {
    let mut parts = content_type.split(';');
    if parts.next()?.trim() != "multipart/related" {
        return None;
    }
    let boundary = parts
        .find_map(|part| part.trim().strip_prefix("boundary="))?
        .trim_matches('"');
    let body = body.strip_prefix(&format!(
        "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n"
    ))?;
    let (metadata, mime) = body.split_once(&format!(
        "\r\n--{boundary}\r\nContent-Type: message/rfc822\r\n\r\n"
    ))?;
    let metadata: Value = serde_json::from_str(metadata).ok()?;
    if metadata["message"].get("raw").is_some() {
        return None;
    }
    let mime = mime.strip_suffix(&format!("\r\n--{boundary}--\r\n"))?;
    Some((metadata, mime))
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
    let hold = if target.starts_with("/upload/gmail/v1/users/me/drafts") {
        gmail.lock().unwrap().hold_upload.take()
    } else if target.starts_with("/gmail/v1/users/me/history") {
        gmail.lock().unwrap().hold_history.take()
    } else {
        None
    };
    if let Some((started, resume)) = hold {
        let _ = started.send(());
        let _ = resume.await;
    }
    let (status, kind, answer) = if target == "/batch/gmail/v1" {
        let mut parts = String::new();
        for line in body.lines().filter(|line| line.starts_with("GET ")) {
            let target = line.split(' ').nth(1).unwrap();
            let (status, answer) = gmail.lock().unwrap().answer("GET", target, "", "");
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
        let content_type = head
            .iter()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
            .map_or("", |(_, value)| value.trim());
        let (answer, held, late) = {
            let mut gmail = gmail.lock().unwrap();
            let held = gmail.hold(method, target);
            let path = target.split('?').next().unwrap();
            let late = gmail
                .late_answer
                .take_if(|(end, ..)| method != "GET" && path.ends_with(*end));
            let answer = gmail.answer(method, target, content_type, &body);
            (answer, held, late)
        };
        if let Some(release) = held {
            release.notified().await;
        }
        if let Some((_, made, resume)) = late {
            let _ = made.send(());
            if resume.await.is_err() {
                return tls.shutdown().await;
            }
        }
        let (status, answer) = answer;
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
pub async fn start_gmail(gmail: Arc<Mutex<Gmail>>) -> u16 {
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
pub async fn start_core(dir: &std::path::Path, port: u16) -> Core {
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
pub async fn sync(core: &Core) {
    core.sync_accounts(Some(&[1])).await.unwrap();
}

/// The subjects in `view` of all accounts together, sorted.
pub async fn subjects(core: &Core, view: View) -> Vec<String> {
    let page = core.list_threads(view, None, None, None, None, (None, 10));
    let threads = page.await.unwrap().threads;
    let mut subjects = threads.into_iter().map(|t| t.subject).collect::<Vec<_>>();
    subjects.sort();
    subjects
}
