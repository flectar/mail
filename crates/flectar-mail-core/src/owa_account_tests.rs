//! An account of Outlook on the web from its sign-in to its removal, over a
//! stand-in browser and service.

use super::*;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use exchange::owa::browser::{SignIns, tests as browser};
use graph::test_server;
use serde_json::{Value, json};
use std::sync::Mutex as StdMutex;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The mailbox: a folder's changes since its start, whose number is the sync
/// state, and the messages by id.
#[derive(Default)]
struct Mailbox {
    changes: Vec<(&'static str, Value)>,
    items: HashMap<String, (Value, String)>,
    /// Every operation asked for.
    asked: Vec<String>,
    /// What its settings say, when not as in [`open_mailbox`].
    settings: Option<Value>,
    /// Answers 401 while set.
    signed_out: bool,
    /// What sending meets.
    sending: Sending,
    /// The messages that went out, as the service was given them.
    sent: Vec<String>,
}

#[derive(Default, Clone, Copy, PartialEq)]
enum Sending {
    #[default]
    Works,
    /// The message goes out, and the answer says that something failed.
    AnswerLost,
    /// One of the recipients isn't understood.
    MissesOne,
    Refused,
}

type Shared = Arc<StdMutex<Mailbox>>;

/// The settings of Ana's mailbox, which say nothing of limits.
fn open_mailbox() -> Value {
    json!({ "SessionSettings": { "UserEmailAddress": "ana@example.com" } })
}

fn days_ago(days: i64) -> String {
    let at = chrono::Utc::now() - chrono::Duration::days(days);
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

const FOLDERS: [&str; 4] = ["in", "sent", "trash", "drafts"];

impl Mailbox {
    fn save_draft(&mut self, mime: String) -> Value {
        let headers = mime::parse_header_block(mime.as_bytes()).unwrap();
        let id = format!("draft-{}", self.changes.len());
        self.add("drafts", &id, &headers.subject, 0);
        let list = |addresses: &[Address]| {
            let all = addresses.iter();
            all.map(|a| json!({ "EmailAddress": a.email, "RoutingType": "SMTP" }))
                .collect::<Vec<_>>()
        };
        let missed = usize::from(self.sending == Sending::MissesOne);
        let (item, kept) = self.items.get_mut(&id).unwrap();
        item["IsDraft"] = true.into();
        item["IsRead"] = true.into();
        item["ToRecipients"] = list(&headers.to).into();
        item["CcRecipients"] = list(&headers.cc).into();
        item["BccRecipients"] = list(&headers.bcc[missed.min(headers.bcc.len())..]).into();
        item["InternetMessageId"] = format!("<{}>", headers.message_id.unwrap()).into();
        *kept = mime;
        json!({ "ResponseClass": "Success", "ResponseCode": "NoError", "Items": [{ "ItemId": { "Id": id, "ChangeKey": "1" } }] })
    }

    fn add(&mut self, folder: &'static str, id: &str, subject: &str, days: i64) {
        let received = days_ago(days);
        let item = json!({
            "__type": "Message:#Exchange", "ItemId": { "Id": id, "ChangeKey": "1" }, "ParentFolderId": { "Id": folder },
            "ItemClass": "IPM.Note", "Subject": subject, "DateTimeReceived": received, "DateTimeSent": received,
            "Size": 200, "IsRead": false, "IsDraft": false, "HasAttachments": false, "Importance": "Normal",
            "Flag": { "FlagStatus": "NotFlagged" }, "InternetMessageId": format!("<{id}@example.com>"),
            "From": { "Mailbox": { "Name": "Bob", "EmailAddress": "bob@example.com", "RoutingType": "SMTP" } },
            "ToRecipients": [{ "Name": "Ana", "EmailAddress": "ana@example.com", "RoutingType": "SMTP" }],
        });
        let mime = format!(
            "From: Bob <bob@example.com>\r\nTo: ana@example.com\r\nSubject: {subject}\r\nMessage-ID: <{id}@example.com>\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nText of {id}\r\n"
        );
        let change = json!({ "ChangeType": "Create", "Item": { "__type": "Message:#Exchange", "ItemId": { "Id": id }, "DateTimeReceived": received } });
        self.changes.push((folder, change));
        self.items.insert(id.to_owned(), (item, mime));
    }

    fn update(&mut self, change: &Value) -> Value {
        let id = change["ItemId"]["Id"].as_str().unwrap();
        let Some((item, _)) = self.items.get_mut(id) else {
            return json!({ "ResponseClass": "Error", "ResponseCode": "ErrorItemNotFound" });
        };
        for update in change["Updates"].as_array().unwrap() {
            let name = update["Path"]["FieldURI"].as_str().unwrap();
            let name = name.split(':').nth(1).unwrap();
            item[name] = update["Item"][name].clone();
        }
        let folder = item["ParentFolderId"]["Id"].as_str().unwrap();
        let folder = FOLDERS.into_iter().find(|f| *f == folder).unwrap();
        let update = json!({ "ChangeType": "Update", "Item": { "__type": "Message:#Exchange", "ItemId": { "Id": id }, "DateTimeReceived": item["DateTimeReceived"] } });
        self.changes.push((folder, update));
        json!({ "ResponseClass": "Success", "ResponseCode": "NoError", "Items": [{ "ItemId": { "Id": id, "ChangeKey": "2" } }] })
    }

    /// Moves a message, which keeps its id: it goes from one folder's changes
    /// and comes in the other's.
    fn shift(&mut self, id: &str, to: &'static str) -> Value {
        let Some((item, _)) = self.items.get_mut(id) else {
            return json!({ "ResponseClass": "Error", "ResponseCode": "ErrorItemNotFound" });
        };
        let from = item["ParentFolderId"]["Id"].as_str().unwrap();
        let from = FOLDERS.into_iter().find(|f| *f == from).unwrap();
        item["ParentFolderId"]["Id"] = to.into();
        let created = json!({ "ChangeType": "Create", "Item": { "__type": "Message:#Exchange", "ItemId": { "Id": id }, "DateTimeReceived": item["DateTimeReceived"] } });
        self.changes.push((
            from,
            json!({ "ChangeType": "Delete", "ItemId": { "Id": id } }),
        ));
        self.changes.push((to, created));
        json!({ "ResponseClass": "Success", "ResponseCode": "NoError", "Items": [{ "ItemId": { "Id": id, "ChangeKey": "2" } }] })
    }

    fn answer(&mut self, action: &str, body: &Value) -> Value {
        self.asked.push(action.to_owned());
        let success = |mut message: Value| {
            message["ResponseClass"] = "Success".into();
            message["ResponseCode"] = "NoError".into();
            message
        };
        let messages = match action {
            "FindFolder" => {
                let folder = |id: &str, name: &str, class: &str, known: &str| {
                    let unread = self.items.values().filter(|(item, _)| {
                        item["ParentFolderId"]["Id"] == id && item["IsRead"] == false
                    });
                    json!({
                        "__type": "Folder:#Exchange", "FolderId": { "Id": id }, "ParentFolderId": { "Id": "root" },
                        "DisplayName": name, "FolderClass": class, "DistinguishedFolderId": known, "UnreadCount": unread.count(),
                    })
                };
                vec![success(
                    json!({ "RootFolder": { "IncludesLastItemInRange": true, "Folders": [
                    folder("in", "Posteingang", "IPF.Note", "inbox"),
                    folder("sent", "Gesendet", "IPF.Note", "sentitems"),
                    folder("trash", "Papierkorb", "IPF.Note", "deleteditems"),
                    folder("drafts", "Entwürfe", "IPF.Note", "drafts"),
                    folder("cal", "Kalender", "IPF.Appointment", "calendar"),
                ] } }),
                )]
            }
            "SyncFolderItems" => {
                let folder = &body["SyncFolderId"]["BaseFolderId"]["Id"];
                let from = body["SyncState"].as_str().map_or(0, |s| s.parse().unwrap());
                let all: Vec<_> = self.changes.iter().filter(|(of, _)| folder == of).collect();
                let end = all.len().min(from + 2);
                let page: Vec<_> = all[from..end].iter().map(|(_, change)| change).collect();
                let mut answer =
                    json!({ "SyncState": end.to_string(), "Changes": { "Changes": page } });
                // As the service does, which says so on the last page alone.
                if end == all.len() {
                    answer["IncludesLastItemInRange"] = true.into();
                }
                vec![success(answer)]
            }
            "GetItem" => body["ItemIds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| match self.items.get(id["Id"].as_str().unwrap()) {
                    None => {
                        json!({ "ResponseClass": "Error", "ResponseCode": "ErrorItemNotFound" })
                    }
                    Some((_, mime)) if body["ItemShape"]["IncludeMimeContent"] == true => success(
                        json!({ "Items": [{ "MimeContent": { "Value": STANDARD.encode(mime) } }] }),
                    ),
                    Some((item, _)) => success(json!({ "Items": [item] })),
                })
                .collect(),
            "CreateItem" => {
                assert_eq!(body["MessageDisposition"], "SaveOnly");
                let mime = body["Items"][0]["MimeContent"]["Value"].as_str().unwrap();
                let mime = String::from_utf8(STANDARD.decode(mime).unwrap()).unwrap();
                vec![self.save_draft(mime)]
            }
            "DeleteItem" => {
                assert_eq!(body["DeleteType"], "MoveToDeletedItems");
                vec![self.shift(body["ItemIds"][0]["Id"].as_str().unwrap(), "trash")]
            }
            "UpdateItem" if body["MessageDisposition"] == "SendAndSaveCopy" => {
                let id = body["ItemChanges"][0]["ItemId"]["Id"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                if self.sending == Sending::Refused {
                    vec![
                        json!({ "ResponseClass": "Error", "ResponseCode": "ErrorSendAsDenied", "MessageText": "not yours" }),
                    ]
                } else {
                    self.sent.push(self.items[&id].1.clone());
                    self.items.get_mut(&id).unwrap().0["IsDraft"] = false.into();
                    let answer = self.shift(&id, "sent");
                    match self.sending {
                        Sending::AnswerLost => vec![
                            json!({ "ResponseClass": "Error", "ResponseCode": "ErrorInternalServerError" }),
                        ],
                        _ => vec![answer],
                    }
                }
            }
            "UpdateItem" => {
                assert_eq!(body["SuppressReadReceipts"], true);
                let changes = body["ItemChanges"].as_array().unwrap();
                changes.iter().map(|change| self.update(change)).collect()
            }
            "MoveItem" => {
                let to = body["ToFolderId"]["BaseFolderId"]["Id"].as_str().unwrap();
                let to = FOLDERS.into_iter().find(|id| *id == to).unwrap();
                let ids = body["ItemIds"].as_array().unwrap();
                ids.iter()
                    .map(|id| self.shift(id["Id"].as_str().unwrap(), to))
                    .collect()
            }
            "FindItem" => {
                assert_eq!(body["ViewFilter"], "Unread");
                let folder = &body["ParentFolderIds"][0]["Id"];
                let unread = self.items.values().map(|(item, _)| item);
                let unread: Vec<_> = unread
                    .filter(|item| {
                        item["ParentFolderId"]["Id"] == *folder && item["IsRead"] == false
                    })
                    .collect();
                vec![success(
                    json!({ "RootFolder": { "IncludesLastItemInRange": true, "Items": unread } }),
                )]
            }
            other => panic!("unexpected {other}"),
        };
        json!({ "Body": { "ResponseMessages": { "Items": messages } } })
    }
}

/// Serves `mailbox` to requests with `token`.
async fn serve(token: &str, mailbox: Shared) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    test_server::route(token, format!("http://{}", listener.local_addr().unwrap()));
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mailbox = mailbox.clone();
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let head = loop {
                    if stream.read_buf(&mut bytes).await.unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some(at) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
                        break at + 4;
                    }
                };
                let headers = String::from_utf8_lossy(&bytes[..head]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map_or(0, |length| length.trim().parse().unwrap());
                while bytes.len() < head + length {
                    if stream.read_buf(&mut bytes).await.unwrap_or(0) == 0 {
                        return;
                    }
                }
                let line = String::from_utf8_lossy(&bytes[..head]).into_owned();
                let action = line.split("action=").nth(1).unwrap();
                let action = action.split('&').next().unwrap();
                let request: Value = serde_json::from_slice(&bytes[head..head + length]).unwrap();
                let (status, body) = {
                    let mut mailbox = mailbox.lock().unwrap();
                    let settings = mailbox.settings.clone().unwrap_or_else(open_mailbox);
                    match mailbox.signed_out {
                        true => (401, String::new()),
                        false if action == "GetOwaUserConfiguration" => (200, settings.to_string()),
                        false => (200, mailbox.answer(action, &request["Body"]).to_string()),
                    }
                };
                let answer = format!(
                    "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            });
        }
    });
}

struct Fixture {
    _dir: tempfile::TempDir,
    core: Core,
    mailbox: Shared,
}

async fn fixture(user: &str) -> Fixture {
    fixture_with(user, &[true; 8]).await
}

async fn fixture_with(user: &str, signed_in: &[bool]) -> Fixture {
    fixture_of(user, signed_in, true).await
}

/// The same in a build that is for a `trial` or not (see
/// `exchange::owa::settings::trial`).
async fn fixture_of(user: &str, signed_in: &[bool], trial: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::for_tests(dir.path());
    let credentials = Arc::new(credentials::DevelopmentFileCredentialStore::new(
        dir.path().join("credentials.json"),
    ));
    let mut core = Core::start_mail_ui_with_credentials(paths.clone(), credentials)
        .await
        .unwrap();
    let token = browser::token(user, 60, user);
    core.web_sign_ins = Arc::new(SignIns::of_build(
        browser::opening(&token, signed_in),
        &paths,
        trial.then(|| dir.path().join(exchange::owa::settings::TRIAL_FILE)),
    ));
    let calendars = core.cal_tasks.clone();
    core.cal_tasks = calendars.with_web_sign_ins(core.web_sign_ins.clone());
    let mailbox = Shared::default();
    serve(&token, mailbox.clone()).await;
    core.start_accounts_now().await;
    Fixture {
        _dir: dir,
        core,
        mailbox,
    }
}

impl Fixture {
    async fn message(&self, subject: &'static str) -> i64 {
        self.until(subject, move |conn| {
            let id = "SELECT id FROM messages WHERE subject = ?1";
            conn.query_row(id, [subject], |row| row.get(0)).ok()
        })
        .await
    }

    async fn act(&self, kind: ActionKind, message: i64) {
        let args = PerformActionArgs {
            kind,
            target: ActionTarget::Messages(vec![message]),
            params: None,
        };
        self.core.perform_action(args).await.unwrap();
    }

    /// Writes a message to Bob and, as Bcc, to Eva, and sends it.
    async fn send(&self, account_id: i64) -> i64 {
        let to = |email: &str| Address {
            name: None,
            email: email.into(),
        };
        let draft = SaveDraftArgs {
            draft_id: None,
            account_id,
            from: None,
            to: vec![to("bob@example.com")],
            cc: vec![],
            bcc: vec![to("eva@example.com")],
            subject: "Grüße".into(),
            body_text: "Schöne Grüße".into(),
            body_html: None,
            mode: "new".into(),
            in_reply_to_message_id: None,
            in_reply_to_header: None,
            attachments: vec![],
            request_read_receipt: false,
            importance: Default::default(),
        };
        let draft = self.core.save_draft(draft).await.unwrap();
        let at_once = |settings: &mut Settings| settings.undo_send_seconds = 0;
        self.core.update_settings(at_once).await.unwrap();
        let send = QueueSendArgs {
            draft_id: draft,
            send_at: None,
            remind_at: None,
        };
        self.core.queue_send(send).await.unwrap();
        draft
    }

    /// Waits until the queue has nothing left to do, and returns why changes
    /// failed for good.
    async fn settled(&self) -> Vec<String> {
        self.until("the changes to go out", |conn| {
            let open =
                "SELECT COUNT(*) FROM pending_actions WHERE state IN ('pending', 'inflight')";
            let open: i64 = conn.query_row(open, [], |row| row.get(0)).unwrap();
            (open == 0).then_some(())
        })
        .await;
        let failed = self.core.db.read(|conn| {
            let failed = "SELECT last_error FROM pending_actions WHERE state = 'failed'";
            let mut stmt = conn.prepare(failed)?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        failed.await.unwrap()
    }

    /// Where a message is here and whether it's read and starred.
    async fn here(&self, message: i64) -> (String, bool, bool) {
        let read = self.core.db.read(move |conn| {
            let sql = "SELECT f.path, m.is_read, m.is_starred FROM messages m
                       JOIN folders f ON f.id = m.folder_id WHERE m.id = ?1";
            Ok(conn.query_row(sql, [message], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?)
        });
        read.await.unwrap()
    }

    /// The same on the server.
    fn there(&self, id: &str) -> (String, bool, bool) {
        let mailbox = self.mailbox.lock().unwrap();
        let item = &mailbox.items[id].0;
        (
            item["ParentFolderId"]["Id"].as_str().unwrap().to_owned(),
            item["IsRead"].as_bool().unwrap(),
            item["Flag"]["FlagStatus"] == "Flagged",
        )
    }

    fn asked(&self, action: &str) -> bool {
        let mailbox = self.mailbox.lock().unwrap();
        mailbox.asked.iter().any(|asked| asked == action)
    }

    /// Waits until `read` finds something in the store.
    async fn until<T: Send + 'static>(
        &self,
        what: &str,
        read: impl Fn(&rusqlite::Connection) -> Option<T> + Send + Clone + 'static,
    ) -> T {
        for _ in 0..500 {
            let read = read.clone();
            if let Some(found) = self.core.db.read(move |conn| Ok(read(conn))).await.unwrap() {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("waited in vain for {what}");
    }

    async fn until_subjects(&self, wanted: &[&str]) {
        let wanted: Vec<_> = wanted.iter().map(|s| (*s).to_owned()).collect();
        self.until(&format!("{wanted:?}"), move |conn| {
            let mut stmt = conn
                .prepare("SELECT subject FROM messages ORDER BY subject")
                .unwrap();
            let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
            let subjects: Vec<_> = rows.map(|row| row.unwrap()).collect();
            (subjects == wanted).then_some(())
        })
        .await;
    }
}

#[tokio::test]
async fn an_account_reads_its_mail_and_follows_its_mailbox() {
    let f = fixture("reads").await;
    {
        let mut mailbox = f.mailbox.lock().unwrap();
        mailbox.add("in", "a", "Hallo", 1);
        mailbox.add("in", "old", "Long ago", 90);
        mailbox.add("in", "c", "Page two", 3);
        mailbox.add("in", "d", "Page two too", 4);
        mailbox.add("in", "e", "Page three", 5);
        mailbox.add("sent", "s", "Re: Hallo", 2);
    }
    let account = f.core.add_owa_account("Ana@example.com").await.unwrap();
    assert_eq!(account.mail_protocol, MailProtocol::Owa);
    // The app keeps a month of it until the user wants more.
    let pages = ["Page three", "Page two", "Page two too"];
    let first = [&["Hallo"][..], &pages, &["Re: Hallo"]].concat();
    f.until_subjects(&first).await;
    let folders = f.core.db.read(|conn| {
        let mut stmt = conn.prepare("SELECT path, role FROM folders ORDER BY path")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    });
    assert_eq!(
        folders.await.unwrap(),
        [
            ("Entwürfe".to_owned(), Some(roles::DRAFTS.to_owned())),
            ("Gesendet".to_owned(), Some(roles::SENT.to_owned())),
            ("Papierkorb".to_owned(), Some(roles::TRASH.to_owned())),
            ("Posteingang".to_owned(), Some(roles::INBOX.to_owned())),
        ]
    );
    let message = f.until("a message", |conn| {
        let id = "SELECT id FROM messages WHERE subject = 'Hallo'";
        conn.query_row(id, [], |row| row.get::<_, i64>(0)).ok()
    });
    let message = message.await;
    // Opening it asks for its text, which comes a little later.
    f.core.get_body(message).await.unwrap();
    f.until("the text", |conn| {
        let text = "SELECT text_body FROM message_bodies";
        let text: Option<String> = conn.query_row(text, [], |row| row.get(0)).ok()?;
        text.filter(|text| text.contains("Text of a"))
    })
    .await;

    {
        let mut mailbox = f.mailbox.lock().unwrap();
        mailbox.add("in", "b", "New", 0);
        let read =
            json!({ "ChangeType": "ReadFlagChange", "ItemId": { "Id": "a" }, "IsRead": true });
        mailbox.changes.push(("in", read));
        mailbox.changes.push((
            "sent",
            json!({ "ChangeType": "Delete", "ItemId": { "Id": "s" } }),
        ));
    }
    f.core.sync_accounts(Some(&[account.id])).await.unwrap();
    let then = [&["Hallo", "New"][..], &pages].concat();
    f.until_subjects(&then).await;
    f.until("the read message", |conn| {
        let read = "SELECT is_read FROM messages WHERE subject = 'Hallo'";
        conn.query_row(read, [], |row| row.get::<_, bool>(0))
            .unwrap()
            .then_some(())
    })
    .await;
    // It asked for nothing that could change the mailbox.
    let mut asked = f.mailbox.lock().unwrap().asked.clone();
    asked.sort();
    asked.dedup();
    assert_eq!(asked, ["FindFolder", "GetItem", "SyncFolderItems"]);
}

#[tokio::test]
async fn without_leave_the_mailbox_is_only_read() {
    let f = fixture("reader").await;
    f.mailbox.lock().unwrap().add("in", "a", "Hallo", 1);
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    let message = f.message("Hallo").await;
    // Mail read here is read here alone, without a word about it, also once
    // the mailbox was read again.
    f.act(ActionKind::MarkRead, message).await;
    assert_eq!(f.settled().await, Vec::<String>::new());
    f.core.sync_accounts(Some(&[account.id])).await.unwrap();
    assert!(f.here(message).await.1);
    assert!(!f.there("a").1);

    f.act(ActionKind::Star, message).await;
    f.act(ActionKind::Trash, message).await;
    let failed = f.settled().await;
    assert_eq!(failed.len(), 2, "{failed:?}");
    assert!(
        failed.iter().all(|reason| reason.contains("only reads")),
        "{failed:?}"
    );
    assert!(!f.asked("UpdateItem") && !f.asked("MoveItem"));
}

#[tokio::test]
async fn allowed_changes_reach_the_mailbox() {
    let f = fixture("writer").await;
    {
        let mut mailbox = f.mailbox.lock().unwrap();
        mailbox.add("in", "a", "Hallo", 1);
        mailbox.add("in", "b", "Other", 1);
    }
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    let message = f.message("Hallo").await;
    f.core
        .set_account_web_changes(account.id, true)
        .await
        .unwrap();
    f.act(ActionKind::MarkRead, message).await;
    f.act(ActionKind::Star, message).await;
    assert_eq!(f.settled().await, Vec::<String>::new());
    assert_eq!(f.there("a"), ("in".into(), true, true));
    f.act(ActionKind::MarkUnread, message).await;
    f.act(ActionKind::Unstar, message).await;
    assert_eq!(f.settled().await, Vec::<String>::new());
    assert_eq!(f.there("a"), ("in".into(), false, false));

    f.act(ActionKind::Trash, message).await;
    assert_eq!(f.settled().await, Vec::<String>::new());
    assert_eq!(f.there("a").0, "trash");
    // It is the same message after the mailbox was read again, and the other
    // one stayed as it was.
    f.core.sync_accounts(Some(&[account.id])).await.unwrap();
    assert_eq!(f.here(message).await, ("Papierkorb".into(), false, false));
    f.until_subjects(&["Hallo", "Other"]).await;
    assert_eq!(f.there("b"), ("in".into(), false, false));

    // Nothing is deleted for good.
    f.act(ActionKind::DeletePermanently, message).await;
    let failed = f.settled().await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(f.there("a").0, "trash");

    f.core
        .set_account_web_changes(account.id, false)
        .await
        .unwrap();
    let other = f.message("Other").await;
    f.act(ActionKind::Star, other).await;
    assert_eq!(f.settled().await.len(), 2);
    assert_eq!(f.there("b"), ("in".into(), false, false));
}

/// An account that may send, once its folders are here.
async fn sender(user: &str, sending: Sending) -> (Fixture, i64) {
    let f = fixture(user).await;
    f.mailbox.lock().unwrap().add("in", "a", "Hallo", 1);
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    f.message("Hallo").await;
    f.core
        .set_account_web_changes(account.id, true)
        .await
        .unwrap();
    f.mailbox.lock().unwrap().sending = sending;
    (f, account.id)
}

#[tokio::test]
async fn a_message_goes_out_once_to_everyone() {
    let (f, account) = sender("sends", Sending::Works).await;
    let message = f.send(account).await;
    assert_eq!(f.settled().await, Vec::<String>::new());
    {
        let mailbox = f.mailbox.lock().unwrap();
        assert_eq!(mailbox.sent.len(), 1);
        let headers = mime::parse_header_block(mailbox.sent[0].as_bytes()).unwrap();
        assert_eq!(headers.to[0].email, "bob@example.com");
        assert_eq!(headers.bcc[0].email, "eva@example.com");
        assert_eq!(headers.subject, "Grüße");
    }
    // The copy the server filed is the message sent here.
    f.core.sync_accounts(Some(&[account])).await.unwrap();
    f.until_subjects(&["Grüße", "Hallo"]).await;
    assert_eq!(f.here(message).await.0, "Gesendet");
}

#[tokio::test]
async fn a_message_whose_answer_got_lost_is_not_sent_again() {
    let (f, account) = sender("lost", Sending::AnswerLost).await;
    f.send(account).await;
    let failed = f.settled().await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0].contains("may have sent"), "{failed:?}");
    f.core.sync_accounts(Some(&[account])).await.unwrap();
    assert_eq!(f.mailbox.lock().unwrap().sent.len(), 1);
}

#[tokio::test]
async fn nothing_is_sent_when_a_recipient_is_missing_or_the_sender_is_refused() {
    for (user, sending, reason) in [
        ("misses", Sending::MissesOne, "every recipient"),
        ("refused", Sending::Refused, "refused"),
    ] {
        let (f, account) = sender(user, sending).await;
        f.send(account).await;
        let failed = f.settled().await;
        assert_eq!(failed.len(), 1, "{failed:?}");
        assert!(failed[0].contains(reason), "{failed:?}");
        let mailbox = f.mailbox.lock().unwrap();
        assert!(mailbox.sent.is_empty());
        // No draft is left behind.
        let drafts = mailbox.items.values();
        assert!(
            !drafts
                .into_iter()
                .any(|(item, _)| item["ParentFolderId"]["Id"] == "drafts")
        );
    }
}

#[tokio::test]
async fn a_message_moved_elsewhere_moves_here() {
    let f = fixture("moved").await;
    f.mailbox.lock().unwrap().add("in", "a", "Hallo", 1);
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    f.message("Hallo").await;
    f.mailbox.lock().unwrap().shift("a", "trash");
    f.core.sync_accounts(Some(&[account.id])).await.unwrap();
    f.until("the message in the trash", |conn| {
        let sql = "SELECT f.path FROM messages m JOIN folders f ON f.id = m.folder_id";
        let path: Option<String> = conn.query_row(sql, [], |row| row.get(0)).ok();
        (path.as_deref() == Some("Papierkorb")).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_second_account_of_the_mailbox_and_sending_are_refused() {
    let f = fixture("twice").await;
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    let again = f.core.add_owa_account("other@example.com").await;
    assert!(matches!(again, Err(CoreError::Auth(_))), "{again:?}");
    // The same address signs the account in again.
    let same = f.core.add_owa_account("ana@example.com").await.unwrap();
    assert_eq!(same.id, account.id);
    let configs = f.core.list_account_configs().await.unwrap();
    assert_eq!(configs.len(), 1);
    assert!(!configs[0].sends_mail());
    assert_eq!(configs[0].settings.mail_history, MailHistory::OneMonth);
}

/// The account's address is the mailbox's own.
#[tokio::test]
async fn a_mailbox_is_added_under_its_own_address_alone() {
    let f = fixture("address").await;
    let other = f.core.add_owa_account("team@example.com").await;
    let error = other.unwrap_err().to_string();
    assert!(
        error.contains("the mailbox of ana@example.com. Enter that address to add it."),
        "{error}"
    );
    f.mailbox.lock().unwrap().settings = Some(json!({ "SessionSettings": {} }));
    let unnamed = f.core.add_owa_account("ana@example.com").await;
    assert!(
        matches!(unnamed, Err(CoreError::Exchange(_))),
        "{unnamed:?}"
    );
    assert!(f.core.list_account_configs().await.unwrap().is_empty());
    f.mailbox.lock().unwrap().settings = None;
    let account = f.core.add_owa_account("ANA@example.com").await.unwrap();
    assert_eq!(account.email.to_lowercase(), "ana@example.com");
}

#[tokio::test]
async fn a_mailbox_that_may_be_limited_is_not_added() {
    let mut limited = open_mailbox();
    limited["ConditionalAccessPolicy"] = json!("ReadOnly");
    for (user, trial, settings, said) in [
        ("untold", false, None, "can't tell"),
        ("limited", true, Some(limited), "Your organization limits"),
    ] {
        let f = fixture_of(user, &[true; 2], trial).await;
        f.mailbox.lock().unwrap().settings = settings;
        let added = f.core.add_owa_account("ana@example.com").await;
        let error = added.unwrap_err().to_string();
        assert!(error.contains(said), "{error}");
        assert!(f.core.list_account_configs().await.unwrap().is_empty());
        // Nothing was asked of it but the settings.
        assert!(f.mailbox.lock().unwrap().asked.is_empty());
    }
}

/// An organization may limit a mailbox later on. The next token's settings
/// say so, and nothing is asked with that token.
#[tokio::test]
async fn a_mailbox_limited_later_is_left_alone_from_then_on() {
    let f = fixture("later").await;
    f.mailbox.lock().unwrap().add("in", "a", "Hallo", 1);
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    f.until_subjects(&["Hallo"]).await;
    let config = f.core.list_account_configs().await.unwrap().remove(0);
    let sign_in = f.core.web_sign_ins.of(&config).unwrap();
    sign_in.forget();
    {
        let mut mailbox = f.mailbox.lock().unwrap();
        let mut settings = open_mailbox();
        settings["ConditionalAccessPolicy"] = json!("ReadOnly");
        mailbox.settings = Some(settings);
        mailbox.add("in", "b", "New", 0);
        mailbox.asked.clear();
    }
    let _ = f.core.sync_accounts(Some(&[account.id])).await;
    f.until("the account to say so", |conn| {
        let said = "SELECT sync_error FROM accounts WHERE sync_error LIKE '%organization limits%'";
        conn.query_row(said, [], |row| row.get::<_, String>(0)).ok()
    })
    .await;
    assert!(f.mailbox.lock().unwrap().asked.is_empty());
    f.until_subjects(&["Hallo"]).await;
}

#[tokio::test]
async fn a_signed_out_account_waits_for_its_user() {
    // It opens to add the account, whose first sync goes on with that
    // sign-in, then once Microsoft has forgotten it, and for the user.
    let f = fixture_with("signed-out", &[true, false, true]).await;
    f.mailbox.lock().unwrap().add("in", "a", "Hallo", 1);
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    f.until_subjects(&["Hallo"]).await;
    f.mailbox.lock().unwrap().signed_out = true;
    let _ = f.core.sync_accounts(Some(&[account.id])).await;
    let state = |wanted: &'static str| {
        move |conn: &rusqlite::Connection| {
            let state = "SELECT sync_state FROM accounts";
            let state: String = conn.query_row(state, [], |row| row.get(0)).unwrap();
            (state == wanted).then_some(())
        }
    };
    f.until("the account to ask for a sign-in", state("needs_reauth"))
        .await;
    {
        let mut mailbox = f.mailbox.lock().unwrap();
        mailbox.signed_out = false;
        mailbox.add("in", "b", "New", 0);
    }
    f.core.add_owa_account("ana@example.com").await.unwrap();
    f.until_subjects(&["Hallo", "New"]).await;
    f.until("the account to be signed in", state("idle")).await;
}

#[tokio::test]
async fn the_mailboxs_calendar_comes_along() {
    let f = fixture("calendar").await;
    let event = |id: &str, title: &str, day: i64| {
        json!({
            "__type": "CalendarItem:#Exchange", "ItemId": { "Id": id, "ChangeKey": "1" }, "ParentFolderId": { "Id": "cal" }, "UID": id,
            "Subject": title, "Start": days_ago(-day), "End": days_ago(-day), "CalendarItemType": "Single", "FreeBusyType": "Busy",
            "IsAllDayEvent": false, "IsMeeting": false, "IsCancelled": false, "StartTimeZoneId": "W. Europe Standard Time",
            "Location": { "DisplayName": "Raum 1" },
        })
    };
    let create = |item: &Value| json!({ "ChangeType": "Create", "Item": item });
    {
        let mut mailbox = f.mailbox.lock().unwrap();
        for (id, title, day) in [
            ("e1", "Besprechung", 1),
            ("e2", "Zahnarzt", 2),
            ("e3", "Urlaub", 3),
        ] {
            let item = event(id, title, day);
            mailbox.changes.push(("cal", create(&item)));
            mailbox.items.insert(id.to_owned(), (item, String::new()));
        }
    }
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    let titles = || async {
        let titles = f.core.calendar_db.read(|conn| {
            let mut stmt = conn.prepare("SELECT summary FROM calendar_events ORDER BY summary")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        });
        titles.await.unwrap()
    };
    let until = |wanted: Vec<&'static str>| async move {
        for _ in 0..500 {
            if titles().await == wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!(
            "waited in vain for {wanted:?}, there is {:?}",
            titles().await
        );
    };
    until(vec!["Besprechung", "Urlaub", "Zahnarzt"]).await;
    {
        let mut mailbox = f.mailbox.lock().unwrap();
        mailbox.items.remove("e2");
        mailbox.changes.push((
            "cal",
            json!({ "ChangeType": "Delete", "ItemId": { "Id": "e2" } }),
        ));
        let moved = event("e1", "Besprechung neu", 4);
        mailbox
            .changes
            .push(("cal", json!({ "ChangeType": "Update", "Item": moved })));
        mailbox.items.insert("e1".into(), (moved, String::new()));
    }
    f.core.cal_tasks.nudge(Some(account.id)).await;
    until(vec!["Besprechung neu", "Urlaub"]).await;
    assert!(!f.asked("UpdateItem") && !f.asked("CreateItem"));
}

#[tokio::test]
async fn a_removed_account_takes_its_browser_profile_along() {
    let f = fixture("removed").await;
    let account = f.core.add_owa_account("ana@example.com").await.unwrap();
    let profile = f.core.web_sign_ins.profile(account.id);
    std::fs::create_dir_all(profile.join("Default")).unwrap();
    f.core.remove_account(account.id).await.unwrap();
    assert!(!profile.exists());
    assert!(f.core.list_account_configs().await.unwrap().is_empty());
}

/// Adds the mailbox of `FLECTAR_OWA_ADDRESS` to a store in `FLECTAR_OWA_DATA`,
/// with a window to sign in, and prints counts only.
#[tokio::test]
#[ignore = "signs in to a real mailbox"]
async fn live_account() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is needed"));
    let paths = Paths::for_tests(std::path::Path::new(&var("FLECTAR_OWA_DATA")));
    std::fs::create_dir_all(&paths.data_dir).unwrap();
    let core = Core::start_mail_ui(paths).await.unwrap();
    core.start_accounts_now().await;
    let address = var("FLECTAR_OWA_ADDRESS");
    let known = core.list_account_configs().await.unwrap();
    if !known
        .iter()
        .any(|config| config.email.eq_ignore_ascii_case(&address))
    {
        core.add_owa_account(&address)
            .await
            .expect("a sign-in in the window");
        println!("account added");
    }
    let count = |sql: &'static str| {
        let db = core.db.clone();
        async move {
            db.read(move |c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?))
                .await
                .unwrap()
        }
    };
    let mut last = -1;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = count("SELECT COUNT(*) FROM messages").await;
        let listed = count("SELECT COUNT(*) FROM folders WHERE ews_item_state IS NULL").await;
        if now == last && listed == 0 {
            break;
        }
        last = now;
    }
    println!(
        "folders {}, messages {}, unread {}, bodies {}, older than 32 days {}, state idle {}",
        count("SELECT COUNT(*) FROM folders").await,
        count("SELECT COUNT(*) FROM messages").await,
        count("SELECT COUNT(*) FROM messages WHERE is_read = 0").await,
        count("SELECT COUNT(*) FROM messages WHERE body_state = 'cached'").await,
        count("SELECT COUNT(*) FROM messages WHERE COALESCE(internal_date, date) < (strftime('%s','now') - 32*86400) * 1000").await,
        count("SELECT sync_state = 'idle' FROM accounts").await,
    );
}
