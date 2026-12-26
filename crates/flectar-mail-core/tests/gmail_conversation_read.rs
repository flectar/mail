//! What changes here while a conversation downloads, against a local Gmail
//! server whose list of the conversation is older than the change.
//!
//! This file keeps to one test, as `support/gmail.rs` explains, which goes
//! through every case and names those that failed.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    ActionKind, ActionTarget, Address, DownloadPolicy, DraftAttachmentIn, PerformActionArgs,
    QueueSendArgs, SaveDraftArgs, View, now_ms,
};
use futures::FutureExt;
use gmail_support::{Gmail, Held, start_core, start_gmail, subjects, sync, trust_server};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, oneshot};

#[path = "support/gmail.rs"]
mod gmail_support;

/// More than a busy machine takes for anything here.
const LONG: Duration = Duration::from_secs(60);

const THEIRS: &str = "Subject: offer\r\nFrom: me@gmail.example\r\n\r\nFrom another app";

/// Wait until `done`, but no longer than [`LONG`].
async fn wait_for(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed() < LONG, "never {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn message_id(mime: &str) -> String {
    let mail = mail_parser::MessageParser::default().parse(mime).unwrap();
    mail.message_id().unwrap().to_owned()
}

/// A message here: its id, its id on Gmail, and whether it is a draft.
type Row = (i64, Option<String>, bool);

/// An account with a conversation, whose bodies come when they are read.
struct Case {
    _dir: tempfile::TempDir,
    gmail: Arc<Mutex<Gmail>>,
    core: Core,
    /// The message that started the conversation.
    offer: i64,
}

impl Case {
    async fn start() -> Self {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let offer = "Subject: offer\r\nFrom: ann@mail.example\r\n\
                     Message-ID: <offer@mail.example>\r\n\r\nWill you take it?";
        gmail.lock().unwrap().start("offer", offer);
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        let headers = core.set_account_download(1, DownloadPolicy::Headers);
        headers.await.unwrap();
        sync(&core).await;
        let mut case = Self {
            _dir: dir,
            gmail,
            core,
            offer: 0,
        };
        case.offer = case.rows().await[0].0;
        case
    }

    fn gmail(&self) -> MutexGuard<'_, Gmail> {
        self.gmail.lock().unwrap()
    }

    /// The account's messages, oldest first.
    async fn rows(&self) -> Vec<Row> {
        let rows = self.core.db.read(|conn| {
            let mut rows = conn.prepare(
                "SELECT id, gm_msgid, is_draft FROM messages WHERE account_id = 1 ORDER BY id",
            )?;
            let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
        });
        rows.await.unwrap()
    }

    /// The id on Gmail of message `id`.
    async fn on_gmail(&self, id: i64) -> Option<String> {
        let rows = self.rows().await;
        rows.into_iter().find(|row| row.0 == id)?.1
    }

    /// Save the reply `draft_id`, or a new one, with `text`.
    async fn save(&self, draft_id: Option<i64>, text: &str) -> i64 {
        self.save_with(draft_id, text, Vec::new()).await
    }

    async fn save_with(
        &self,
        draft_id: Option<i64>,
        text: &str,
        attachments: Vec<DraftAttachmentIn>,
    ) -> i64 {
        let reply = SaveDraftArgs {
            draft_id,
            account_id: 1,
            from: None,
            to: vec![Address {
                name: None,
                email: "ann@mail.example".into(),
            }],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "offer".into(),
            body_text: text.into(),
            body_html: None,
            mode: "reply".into(),
            in_reply_to_message_id: Some(self.offer),
            in_reply_to_header: None,
            attachments,
            request_read_receipt: false,
            importance: Default::default(),
        };
        self.core.save_draft(reply).await.unwrap()
    }

    /// A reply that is on Gmail.
    async fn uploaded(&self) -> i64 {
        let draft = self.save(None, "First").await;
        sync(&self.core).await;
        assert_eq!(self.gmail().calls, ["create offer2"]);
        draft
    }

    async fn send(&self, draft_id: i64, send_at: Option<i64>) -> i64 {
        let send = QueueSendArgs {
            draft_id,
            send_at,
            remind_at: None,
        };
        self.core.queue_send(send).await.unwrap().action_id
    }

    async fn write(&self, sql: &'static str) {
        let written = self.core.db.write(|conn| Ok(conn.execute_batch(sql)?));
        written.await.unwrap();
    }

    /// Saves from here on wait, before they prepare what they upload.
    async fn hold_saves(&self) {
        self.write(
            "CREATE TRIGGER hold_saves AFTER INSERT ON pending_actions
             WHEN NEW.kind = 'save_draft'
             BEGIN
               UPDATE pending_actions SET not_before = 99999999999999 WHERE id = NEW.id;
             END;",
        )
        .await;
    }

    async fn release_saves(&self) {
        self.write(
            "DROP TRIGGER hold_saves;
             UPDATE pending_actions SET not_before = NULL
             WHERE kind = 'save_draft' AND state = 'pending';",
        )
        .await;
        sync(&self.core).await;
    }

    /// Read the whole conversation, which has another message after the draft.
    async fn read_past_the_draft(&self) {
        let more = "Subject: Re: offer\r\nFrom: ann@mail.example\r\n\r\nWell?";
        self.gmail().receive("offer3", "offer", more);
        sync(&self.core).await;
        let last = self.rows().await.last().unwrap().0;
        let release = self.read().await;
        self.answer(release).await;
        wait_for("got the text after the draft", async || {
            self.core.get_body(last).await.unwrap().body_state == "cached"
        })
        .await;
    }

    /// Gmail refuses the save of `draft` with the text "Second", so it fails
    /// for good. `before` runs while that save waits.
    async fn refused_save(&self, draft: i64, before: impl AsyncFnOnce()) {
        self.hold_saves().await;
        self.save(Some(draft), "Second").await;
        before().await;
        self.gmail().refusing_drafts = true;
        self.release_saves().await;
        wait_for("gave up the save", async || {
            let failed = self.core.db.read(|conn| {
                Ok(conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM pending_actions
                                    WHERE kind = 'save_draft' AND state = 'failed')",
                    [],
                    |row| row.get(0),
                )?)
            });
            failed.await.unwrap()
        })
        .await;
        self.gmail().refusing_drafts = false;
    }

    /// The draft has the text "Second" here, whose save makes way for the next
    /// send.
    async fn stopped_save(&self, draft: i64) {
        self.hold_saves().await;
        self.save(Some(draft), "Second").await;
        self.write("DROP TRIGGER hold_saves").await;
    }

    /// Another app writes `text` in the draft that has "First" on Gmail, and
    /// keeps its Message-ID.
    fn write_elsewhere(&self, text: &str) {
        let mut gmail = self.gmail();
        let mime = gmail.drafts["offer2"].mime.replace("First", text);
        assert!(mime.contains(text), "{mime}");
        gmail.write("offer2", &mime);
    }

    /// Both texts are here as drafts, that of this device under `draft`, and
    /// it goes up as a draft of its own.
    async fn keeps_both(&self, draft: i64) {
        sync(&self.core).await;
        let rows = self.rows().await;
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!((rows[1].0, rows[1].2), (draft, true));
        assert_ne!(
            rows[1].1,
            Some(self.gmail().drafts["offer2"].message.clone())
        );
        assert!(rows[2].1.is_some() && rows[2].2, "{rows:?}");
        assert_eq!(self.text(draft).await, "Second");
        let theirs = rows[2].0;
        let release = self.read().await;
        self.answer(release).await;
        wait_for("got the other app's text", async || {
            self.core.get_body(theirs).await.unwrap().body_state == "cached"
        })
        .await;
        assert_eq!(self.text(theirs).await, "Theirs");

        self.save(Some(draft), "Third").await;
        wait_for("saved the draft on Gmail", async || {
            let gmail = self.gmail();
            let ours = gmail.drafts.get("offer3");
            ours.is_some_and(|ours| ours.mime.contains("Third"))
        })
        .await;
        let gmail = self.gmail();
        assert!(gmail.drafts["offer2"].mime.contains("Theirs"));
        let ours = &gmail.drafts["offer3"].mime;
        assert!(ours.contains("Third"), "{ours}");
        // It is still the reply that the user began.
        let mail = mail_parser::MessageParser::default().parse(ours).unwrap();
        assert_eq!(mail.in_reply_to().as_text(), Some("offer@mail.example"));
        assert_ne!(message_id(ours), message_id(&gmail.drafts["offer2"].mime));
    }

    async fn text(&self, id: i64) -> String {
        let body = self.core.get_body(id).await.unwrap();
        body.text_body.unwrap().trim().to_owned()
    }

    async fn send_now(&self, send: i64) {
        assert!(self.core.send_now(send).await.unwrap());
        let sent = tokio::time::timeout(LONG, self.core.wait_for_send(send));
        sent.await.expect("the send waits").unwrap();
    }

    /// Have `send` go out now, though its first try fails. Someone who watches
    /// it would stop it then, so this looks at the queue alone.
    async fn send_at_last(&self, send: i64) {
        assert!(self.core.send_now(send).await.unwrap());
        wait_for("sent the draft", async || {
            let state = self.core.db.read(move |conn| {
                let sql = "SELECT state FROM pending_actions WHERE id = ?1";
                Ok(conn.query_row(sql, [send], |row| row.get::<_, String>(0))?)
            });
            state.await.unwrap() == "done"
        })
        .await;
    }

    /// Another of the user's devices could have sent the message of `send`.
    async fn check_first(&self, send: i64) {
        let noted = self.core.db.write(move |conn| {
            let sql = "UPDATE pending_actions
                       SET payload = json_set(payload, '$.checkFirst', json('true'))
                       WHERE id = ?1";
            Ok(conn.execute(sql, [send])?)
        });
        assert_eq!(noted.await.unwrap(), 1);
    }

    /// Have `send` go out now, which fails for good. Returns what it says.
    async fn refused_send(&self, send: i64) -> String {
        assert!(self.core.send_now(send).await.unwrap());
        let sent = tokio::time::timeout(LONG, self.core.wait_for_send(send));
        let refused = sent.await.expect("the send waits");
        refused.unwrap_err().to_string()
    }

    /// Open the conversation. Gmail lists it as it is now, and answers only
    /// at [`Self::answer`].
    async fn read(&self) -> Arc<Notify> {
        let release = Arc::new(Notify::new());
        self.gmail().held = Some(Held {
            thread: "offer".into(),
            release: release.clone(),
        });
        self.core.stored_message(self.offer).await.unwrap();
        wait_for("asked for the conversation", async || {
            self.gmail().held.is_none()
        })
        .await;
        release
    }

    /// Let Gmail answer, and wait until the conversation is stored.
    async fn answer(&self, release: Arc<Notify>) {
        release.notify_one();
        wait_for("got the text of the message", async || {
            let body = self.core.get_body(self.offer).await.unwrap();
            body.body_state == "cached"
        })
        .await;
    }
}

/// A later save replaces the draft's message on Gmail.
async fn an_update_of_a_draft() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let first = case.on_gmail(draft).await;
    let release = case.read().await;
    case.save(Some(draft), "Second").await;
    wait_for("uploaded the second version", async || {
        case.on_gmail(draft).await != first
    })
    .await;
    let second = case.on_gmail(draft).await;
    case.answer(release).await;

    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1], (draft, second, true));
    let body = case.core.get_body(draft).await.unwrap();
    assert_eq!(body.text_body.unwrap().trim(), "Second");
}

/// The reply goes out, which makes a draft of the newest text first.
async fn a_send() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let release = case.read().await;
    let send = case.send(draft, None).await;
    case.send_now(send).await;
    case.answer(release).await;

    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1], (draft, Some("offer2-sent".into()), false));
}

/// The conversation is read once Gmail has sent the reply, but before it
/// says so.
async fn a_send_whose_answer_is_late() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let (made, sent) = oneshot::channel();
    let (resume, late) = oneshot::channel();
    case.gmail().late_answer = Some(("/drafts/send", made, late));
    let send = case.send(draft, None).await;
    assert!(case.core.send_now(send).await.unwrap());
    let sent = tokio::time::timeout(LONG, sent);
    sent.await.expect("the send waits").unwrap();
    let release = case.read().await;
    case.answer(release).await;
    resume.send(()).unwrap();
    let done = tokio::time::timeout(LONG, case.core.wait_for_send(send));
    done.await.expect("the send never ends").unwrap();

    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1], (draft, Some("offer2-sent".into()), false));
}

/// An answer comes, and a pass stores it.
async fn a_new_message() {
    let case = Case::start().await;
    let release = case.read().await;
    let more = "Subject: Re: offer\r\nFrom: ann@mail.example\r\n\r\nWell?";
    case.gmail().receive("more", "offer", more);
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    case.answer(release).await;
    assert_eq!(case.rows().await, rows);
}

async fn a_discarded_draft() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let release = case.read().await;
    case.core.delete_draft(draft).await.unwrap();
    case.answer(release).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// Gmail has the new draft and lists it, but its answer to the upload isn't
/// here yet.
async fn an_upload_whose_answer_is_late() {
    let case = Case::start().await;
    let (made, uploaded) = oneshot::channel();
    let (resume, late) = oneshot::channel();
    case.gmail().late_answer = Some(("/drafts", made, late));
    let draft = case.save(None, "First").await;
    let uploaded = tokio::time::timeout(LONG, uploaded);
    uploaded.await.expect("the upload waits").unwrap();
    let release = case.read().await;
    case.answer(release).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1], (draft, None, true));

    resume.send(()).unwrap();
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[1].0, rows[1].2), (draft, true));
    assert_eq!(case.gmail().calls, ["create offer2"]);
}

/// Another app changes the draft while a save of it here waits.
async fn a_save_that_waits_for_a_draft_changed_elsewhere() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let (started, uploading) = oneshot::channel();
    let (resume, paused) = oneshot::channel();
    case.gmail().hold_upload = Some((started, paused));
    case.save(Some(draft), "Second").await;
    let uploading = tokio::time::timeout(LONG, uploading);
    uploading.await.expect("the save waits").unwrap();
    case.gmail().write("offer2", THEIRS);
    let release = case.read().await;
    case.answer(release).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[1].0, rows[1].2), (draft, true));

    resume.send(()).unwrap();
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[1].0, rows[1].2), (draft, true));
    assert_eq!(case.gmail().calls, ["create offer2", "update offer2"]);
    assert!(case.gmail().drafts["offer2"].mime.contains("Second"));
}

/// The first try of the save fails, and a pass reads the other app's version
/// before the next one. Gmail keeps one draft, with what was written here.
async fn a_save_that_waits_over_a_pass() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.gmail().write("offer2", THEIRS);
    case.gmail().failing = Some("/drafts/offer2");
    case.save(Some(draft), "Second").await;
    wait_for("tried the save", async || case.gmail().failing.is_none()).await;
    sync(&case.core).await;
    wait_for("saved the draft on Gmail", async || {
        case.gmail().drafts["offer2"].mime.contains("Second")
    })
    .await;
    sync(&case.core).await;

    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[1].0, rows[1].2), (draft, true));
    assert_eq!(case.gmail().calls, ["create offer2", "update offer2"]);
    let body = case.core.get_body(draft).await.unwrap();
    assert_eq!(body.text_body.unwrap().trim(), "Second");
}

/// The same for a pass, which reads the draft while its scheduled send waits.
async fn a_scheduled_send_of_a_draft_changed_elsewhere() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
    case.write_elsewhere("Theirs");
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[1].0, rows[1].2), (draft, true));

    // The other app's text goes up again as a draft of its own first. While
    // that fails, nothing goes out.
    case.gmail().failing = Some("/upload/gmail/v1/users/me/drafts");
    case.send_at_last(send).await;
    assert!(case.gmail().failing.is_none());
    let calls = case.gmail().calls.clone();
    let aside = [
        "create offer2",
        "create offer3",
        "update offer2",
        "send offer2",
    ];
    assert_eq!(calls, aside);
    assert!(case.gmail().drafts["offer2"].mime.contains("First"));
    assert!(case.gmail().drafts["offer3"].mime.contains("Theirs"));

    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[1], (draft, Some("offer2-sent".into()), false));
    assert!(rows[2].2, "{rows:?}");
    let theirs = rows[2].0;
    let release = case.read().await;
    case.answer(release).await;
    wait_for("got the other app's text", async || {
        case.core.get_body(theirs).await.unwrap().body_state == "cached"
    })
    .await;

    // It doesn't count as sent with the first one.
    let send = case.send(theirs, None).await;
    case.send_now(send).await;
    assert_eq!(case.gmail().calls.last().unwrap(), "send offer3");
}

/// The next save after one that failed for good, or after a send that was
/// taken back, leaves the other app's version and goes up beside it.
async fn a_later_save_of_a_draft_changed_elsewhere() {
    for taken_back in [true, false] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        if taken_back {
            case.hold_saves().await;
            case.save(Some(draft), "Second").await;
            let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
            case.release_saves().await;
            case.write_elsewhere("Theirs");
            assert!(case.core.cancel_send(send).await.unwrap());
        } else {
            case.refused_save(draft, async || {}).await;
            case.write_elsewhere("Theirs");
            case.save(Some(draft), "Second").await;
        }
        wait_for("saved the draft on Gmail", async || {
            case.gmail().calls.last().unwrap() == "create offer3"
        })
        .await;
        case.keeps_both(draft).await;
        let calls = case.gmail().calls.clone();
        assert_eq!(calls, ["create offer2", "create offer3", "update offer3"]);
    }
}

/// The save reached Gmail, but its answer was lost. The next one finds its own
/// text there and takes that over.
async fn a_later_save_of_a_draft_that_is_there() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let first = case.on_gmail(draft).await;
    case.refused_save(draft, async || {}).await;
    case.write_elsewhere("Second");
    case.save(Some(draft), "Second").await;
    // It is written once more, as the sender may differ.
    wait_for("saved the draft on Gmail", async || {
        let there = case.gmail().drafts["offer2"].message.clone();
        case.gmail().calls.len() == 2 && case.on_gmail(draft).await == Some(there)
    })
    .await;
    assert_ne!(case.on_gmail(draft).await, first);
    assert_eq!(case.gmail().calls, ["create offer2", "update offer2"]);
}

/// The draft goes out from another app before an ordinary save. The newer text
/// is a draft of its own then, and doesn't count as sent.
async fn a_save_of_a_draft_sent_elsewhere() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.gmail().change("offer2", &["SENT"], &["DRAFT"]);
    case.save(Some(draft), "Second").await;
    wait_for("saved the draft on Gmail", async || {
        case.gmail().drafts.contains_key("offer3")
    })
    .await;
    let ids = ["offer2", "offer3"].map(|id| message_id(&case.gmail().drafts[id].mime));
    assert_ne!(ids[0], ids[1]);
    let send = case.send(draft, None).await;
    case.send_now(send).await;
    assert_eq!(case.gmail().calls.last().unwrap(), "send offer3");
}

/// The same while the draft is scheduled. That send would take the older text
/// for its own, so it asks. The search may know of the older one only later.
async fn a_save_of_a_scheduled_draft_sent_elsewhere() {
    for behind in [false, true] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
        case.gmail().change("offer2", &["SENT"], &["DRAFT"]);
        case.gmail().search_behind = behind;
        case.save(Some(draft), "Second").await;
        wait_for("saved the draft on Gmail", async || {
            case.gmail().drafts.contains_key("offer3")
        })
        .await;
        case.gmail().search_behind = false;
        let ids = ["offer2", "offer3"].map(|id| message_id(&case.gmail().drafts[id].mime));
        assert_eq!(ids[0] == ids[1], behind);
        if behind {
            let said = case.refused_send(send).await;
            assert!(
                said.contains("a copy of this message went out already"),
                "{said}"
            );
        }
        let ended = case.core.db.read(move |conn| {
            Ok(conn.query_row(
                "SELECT state, json_extract(payload, '$.uncertain') IS 1
                 FROM pending_actions WHERE id = ?1",
                [send],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
            )?)
        });
        assert_eq!(ended.await.unwrap(), ("failed".to_owned(), true));
        let mut calls = vec!["create offer2", "create offer3"];
        if behind {
            // The draft made anew gets a Message-ID of its own.
            wait_for("saved the draft on Gmail again", async || {
                case.gmail().calls.len() > calls.len()
            })
            .await;
            calls.push("update offer3");
            let id = message_id(&case.gmail().drafts["offer3"].mime);
            assert_ne!(id, ids[1]);
        }
        assert_eq!(case.gmail().calls, calls);
        assert_eq!(case.text(draft).await, "Second");
        let send = case.send(draft, None).await;
        case.send_now(send).await;
        let last = case.gmail().calls.last().unwrap().clone();
        assert!(last.starts_with("send ") && last != "send offer2", "{last}");
    }
}

/// A send right after a save or a send that failed for good puts the other
/// app's text aside first.
async fn a_send_after_a_refusal_of_a_draft_changed_elsewhere() {
    for after_send in [false, true] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        if after_send {
            case.stopped_save(draft).await;
            case.gmail().refusing_drafts = true;
            let send = case.send(draft, None).await;
            case.refused_send(send).await;
            case.gmail().refusing_drafts = false;
        } else {
            case.refused_save(draft, async || {}).await;
        }
        case.write_elsewhere("Theirs");
        let send = case.send(draft, None).await;
        case.send_now(send).await;
        let gmail = case.gmail();
        let aside = [
            "create offer2",
            "create offer3",
            "update offer2",
            "send offer2",
        ];
        assert_eq!(gmail.calls, aside, "after a send: {after_send}");
        assert!(gmail.drafts["offer2"].mime.contains("Second"));
        assert!(gmail.drafts["offer3"].mime.contains("Theirs"));
    }
}

/// Gmail takes the other app's text as a draft of its own, but its answer is
/// lost, or the step after it fails while the search doesn't know that draft
/// yet. The next try makes no second one.
async fn a_scheduled_send_that_put_a_text_aside_before() {
    for lost in [true, false] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
        case.write_elsewhere("Theirs");
        if lost {
            let (made, was_made) = oneshot::channel();
            let (resume, resumed) = oneshot::channel::<()>();
            case.gmail().late_answer = Some(("/drafts", made, resumed));
            tokio::join!(case.send_at_last(send), async {
                was_made.await.unwrap();
                drop(resume);
            });
        } else {
            case.gmail().search_behind = true;
            case.gmail().failing = Some("/upload/gmail/v1/users/me/drafts/offer2");
            case.send_at_last(send).await;
            assert!(case.gmail().failing.is_none());
        }
        let aside = [
            "create offer2",
            "create offer3",
            "update offer2",
            "send offer2",
        ];
        assert_eq!(case.gmail().calls, aside, "a lost answer: {lost}");
    }
}

/// Gmail refuses the other app's text as a draft of its own. The send ends and
/// says why, and nothing goes out.
async fn a_scheduled_send_that_cannot_put_a_text_aside() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
    case.write_elsewhere("Theirs");
    case.gmail().refusing_drafts = true;
    let said = case.refused_send(send).await;
    assert_eq!(
        said,
        "Gmail has another version of this draft and didn't keep it as a draft of its own, so \
         nothing was sent. Copy what you need from the version in Gmail, delete it there, and \
         send this one again."
    );
    assert_eq!(case.gmail().calls, ["create offer2"]);
    assert!(case.gmail().drafts["offer2"].mime.contains("Theirs"));
}

/// Another app sends the draft as Gmail has it, before a send of the newer text
/// goes out. That one asks, and the newer text can still be sent.
async fn a_send_of_a_draft_sent_elsewhere() {
    for scheduled in [false, true] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        let first = case.on_gmail(draft).await;
        case.stopped_save(draft).await;
        let at = scheduled.then(|| now_ms() + 3_600_000);
        let send = case.send(draft, at).await;
        case.gmail().change("offer2", &["SENT"], &["DRAFT"]);
        let said = case.refused_send(send).await;
        assert!(
            said.contains("a copy of this message went out already"),
            "{said}"
        );
        assert_eq!(case.gmail().calls, ["create offer2"]);
        sync(&case.core).await;
        let rows = case.rows().await;
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[1], (draft, None, true));
        assert_eq!((&rows[2].1, rows[2].2), (&first, false));
        assert_eq!(case.text(draft).await, "Second");
        let send = case.send(draft, None).await;
        case.send_now(send).await;
        assert_eq!(case.gmail().calls.last().unwrap(), "send offer3");
    }
}

/// A send that checks first ends when the user changed the draft on another
/// device or threw it away there. The text here can still be saved or sent.
async fn a_send_that_checks_first_of_a_draft_changed_elsewhere() {
    for how in ["changed", "in Trash", "deleted", "deleted meanwhile"] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
        case.check_first(send).await;
        match how {
            "changed" => case.write_elsewhere("Theirs"),
            "in Trash" => case.gmail().change("offer2", &["TRASH"], &[]),
            // Right after the send has looked at it.
            "deleted meanwhile" => case.gmail().discarding = Some("offer2".into()),
            _ => drop(case.gmail().drafts.remove("offer2")),
        }
        let said = case.refused_send(send).await;
        assert_eq!(
            said,
            "This message was changed or deleted on another device or in another app, so it \
             wasn't sent. Look at it again before you send it.",
            "{how}"
        );
        assert_eq!(case.gmail().calls, ["create offer2"], "{how}");
        if how == "changed" {
            case.save(Some(draft), "Second").await;
            wait_for("saved the draft on Gmail", async || {
                case.gmail().calls.last().unwrap() == "create offer3"
            })
            .await;
            case.keeps_both(draft).await;
            continue;
        }
        sync(&case.core).await;
        assert_eq!(case.text(draft).await, "First", "{how}");
        let send = case.send(draft, None).await;
        case.send_now(send).await;
        let new = if how == "in Trash" {
            "offer3"
        } else {
            "offer2"
        };
        let calls = [
            "create offer2",
            &format!("create {new}"),
            &format!("send {new}"),
        ];
        assert_eq!(case.gmail().calls, calls, "{how}");
    }
}

/// The same on a device that sends the draft for the one that scheduled it.
async fn a_send_for_another_device_that_checks_first() {
    for trashed in [true, false] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
        case.check_first(send).await;
        case.write(
            "UPDATE pending_actions SET payload = json_set(payload, '$.asIs', json('true'))
             WHERE kind = 'send'",
        )
        .await;
        if trashed {
            case.gmail().change("offer2", &["TRASH"], &[]);
        } else {
            case.gmail().drafts.remove("offer2");
        }
        let said = case.refused_send(send).await;
        assert!(
            said.starts_with("This message was changed or deleted"),
            "{said}"
        );
        assert_eq!(case.gmail().calls, ["create offer2"], "{trashed}");
    }
}

/// A send that checks first goes out when Gmail has the draft as it is here.
async fn a_send_that_checks_first() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
    case.check_first(send).await;
    case.send_now(send).await;
    let calls = ["create offer2", "update offer2", "send offer2"];
    assert_eq!(case.gmail().calls, calls);
}

/// Gmail refuses a send before it has the newest text, and another device
/// sends the draft as Gmail has it.
async fn a_refused_send_of_a_draft_sent_elsewhere() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let first = case.on_gmail(draft).await;
    case.stopped_save(draft).await;
    case.gmail().refusing_drafts = true;
    let send = case.send(draft, None).await;
    case.refused_send(send).await;
    case.gmail().refusing_drafts = false;
    case.gmail().change("offer2", &["SENT"], &["DRAFT"]);
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[1], (draft, None, true));
    assert_eq!((&rows[2].1, rows[2].2), (&first, false));
    assert_eq!(case.text(draft).await, "Second");
}

/// Another app threw the draft away, or sent it and the search doesn't know
/// that yet. So the new one has a Message-ID of its own.
async fn a_later_save_of_a_draft_that_is_gone() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.refused_save(draft, async || {}).await;
    let gone = case.gmail().drafts.remove("offer2").unwrap();
    case.save(Some(draft), "Second").await;
    wait_for("saved the draft on Gmail", async || {
        case.gmail().drafts.contains_key("offer2")
    })
    .await;
    let saved = case.gmail().drafts["offer2"].mime.clone();
    assert!(saved.contains("Second"), "{saved}");
    assert_ne!(message_id(&saved), message_id(&gone.mime));
}

/// The draft changes here and is scheduled before that is on Gmail, which
/// still has the text before. That one must not go out.
async fn a_scheduled_send_of_a_newer_text() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.hold_saves().await;
    case.save(Some(draft), "Second").await;
    let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
    case.read_past_the_draft().await;
    assert_eq!(case.text(draft).await, "Second");

    case.send_now(send).await;
    let sent = case.gmail().drafts["offer2"].mime.clone();
    assert!(sent.contains("Second") && !sent.contains("First"), "{sent}");
}

/// The same for a save that waits.
async fn a_save_of_a_newer_text() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.hold_saves().await;
    case.save(Some(draft), "Second").await;
    case.read_past_the_draft().await;
    assert_eq!(case.text(draft).await, "Second");

    case.release_saves().await;
    wait_for("saved the draft on Gmail", async || {
        case.gmail().calls.last().unwrap() == "update offer2"
    })
    .await;
    let saved = case.gmail().drafts["offer2"].mime.clone();
    assert!(saved.contains("Second"), "{saved}");
}

/// The same for a file that was taken out of the draft.
async fn a_scheduled_send_without_a_file() {
    let case = Case::start().await;
    let path = case._dir.path().join("plan.txt");
    std::fs::write(&path, "The plan").unwrap();
    let file = DraftAttachmentIn {
        file_path: path.to_str().unwrap().into(),
        filename: "plan.txt".into(),
        mime_type: None,
    };
    let draft = case.save_with(None, "First", vec![file]).await;
    sync(&case.core).await;
    let uploaded = case.gmail().drafts["offer2"].mime.clone();
    assert!(uploaded.contains("plan.txt"), "{uploaded}");
    case.hold_saves().await;
    case.save(Some(draft), "Second").await;
    let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
    case.read_past_the_draft().await;

    case.send_now(send).await;
    let sent = case.gmail().drafts["offer2"].mime.clone();
    assert!(!sent.contains("plan.txt"), "{sent}");
}

/// A send stopped the save of the newest text. Taken back, it leaves the save
/// to do, or Gmail would keep the text before.
async fn a_send_taken_back() {
    for undo in [true, false] {
        let case = Case::start().await;
        let draft = case.uploaded().await;
        case.hold_saves().await;
        case.save(Some(draft), "Second").await;
        let send = case.send(draft, Some(now_ms() + 3_600_000)).await;
        case.release_saves().await;
        assert_eq!(case.gmail().calls, ["create offer2"]);

        if undo {
            assert!(case.core.cancel_send(send).await.unwrap());
        } else {
            case.core.cancel_scheduled_send(draft).await.unwrap();
        }
        wait_for("saved the draft on Gmail", async || {
            case.gmail().calls.last().unwrap() == "update offer2"
        })
        .await;
        let saved = case.gmail().drafts["offer2"].mime.clone();
        assert!(saved.contains("Second"), "{saved}");
    }
}

/// Gmail refuses the save, and still has the text before. Neither a pass nor
/// the reader puts that over the newer one.
async fn a_refused_save() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let first = case.on_gmail(draft).await;
    case.refused_save(draft, async || {
        case.write("UPDATE messages SET subject = 'Newer offer' WHERE is_draft = 1")
            .await;
    })
    .await;
    case.read_past_the_draft().await;
    assert_eq!(case.on_gmail(draft).await, first);
    assert_eq!(case.text(draft).await, "Second");
    let subject = case.core.db.read(move |conn| {
        let sql = "SELECT subject FROM messages WHERE id = ?1";
        Ok(conn.query_row(sql, [draft], |row| row.get::<_, String>(0))?)
    });
    assert_eq!(subject.await.unwrap(), "Newer offer");
}

/// Another app changes the draft once the save has failed.
async fn a_refused_save_of_a_draft_changed_later() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.refused_save(draft, async || {}).await;
    sync(&case.core).await;
    case.write_elsewhere("Theirs");
    case.keeps_both(draft).await;
}

/// A pass reads the other app's version while the save still waits.
async fn a_refused_save_of_a_draft_changed_before() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    case.refused_save(draft, async || {
        case.write_elsewhere("Theirs");
        sync(&case.core).await;
    })
    .await;
    case.keeps_both(draft).await;
}

/// Another device sends the draft as Gmail has it.
async fn a_refused_save_of_a_draft_sent_elsewhere() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let first = case.on_gmail(draft).await;
    case.refused_save(draft, async || {}).await;
    case.gmail().change("offer2", &["SENT"], &["DRAFT"]);
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[1], (draft, None, true));
    assert_eq!((&rows[2].1, rows[2].2), (&first, false));
    assert_eq!(case.text(draft).await, "Second");
}

/// The message is archived and marked read, and a pass has read that from
/// Gmail before the older list comes.
async fn an_archived_message() {
    let case = Case::start().await;
    let release = case.read().await;
    for kind in [ActionKind::Archive, ActionKind::MarkRead] {
        let args = PerformActionArgs {
            kind,
            target: ActionTarget::Messages(vec![case.offer]),
            params: None,
        };
        case.core.perform_action(args).await.unwrap();
    }
    wait_for("archived the message on Gmail", async || {
        case.gmail().drafts["offer"].labels.is_empty()
    })
    .await;
    sync(&case.core).await;
    case.answer(release).await;

    let offer = case.offer;
    let stored = case.core.db.read(move |conn| {
        Ok(conn.query_row(
            "SELECT m.is_read, f.role FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.id = ?1",
            [offer],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?)),
        )?)
    });
    assert_eq!(stored.await.unwrap(), (true, "archive".to_owned()));
    assert!(subjects(&case.core, View::Inbox).await.is_empty());
}

/// A message goes from Gmail before its text is read. It comes before the
/// other one in the conversation.
async fn a_message_that_is_gone() {
    let case = Case::start().await;
    let invitation = "Subject: Re: offer\r\nFrom: ann@mail.example\r\n\
                      Content-Type: text/calendar\r\n\
                      Content-Disposition: attachment; filename=\"invite.ics\"\r\n\r\n\
                      BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n";
    case.gmail().receive("again", "offer", invitation);
    sync(&case.core).await;
    case.gmail().gone = Some("/attachments/");
    let release = case.read().await;
    case.answer(release).await;
    let requests = case.gmail().requests.clone();
    assert!(
        requests.iter().any(|asked| asked.contains("/attachments/")),
        "{requests:?}"
    );
}

#[test]
fn what_changes_while_a_conversation_downloads_stays() {
    trust_server();
    let mut failed = Vec::new();
    macro_rules! run {
        ($($case:ident),* $(,)?) => {$(
            let runtime = tokio::runtime::Runtime::new().unwrap();
            if runtime.block_on(AssertUnwindSafe($case()).catch_unwind()).is_err() {
                failed.push(stringify!($case));
            }
        )*};
    }
    run![
        an_update_of_a_draft,
        a_send,
        a_send_whose_answer_is_late,
        a_new_message,
        a_discarded_draft,
        an_upload_whose_answer_is_late,
        a_save_that_waits_for_a_draft_changed_elsewhere,
        a_save_that_waits_over_a_pass,
        a_scheduled_send_of_a_draft_changed_elsewhere,
        a_later_save_of_a_draft_changed_elsewhere,
        a_later_save_of_a_draft_that_is_there,
        a_later_save_of_a_draft_that_is_gone,
        a_save_of_a_draft_sent_elsewhere,
        a_save_of_a_scheduled_draft_sent_elsewhere,
        a_send_after_a_refusal_of_a_draft_changed_elsewhere,
        a_scheduled_send_that_put_a_text_aside_before,
        a_scheduled_send_that_cannot_put_a_text_aside,
        a_scheduled_send_of_a_newer_text,
        a_save_of_a_newer_text,
        a_scheduled_send_without_a_file,
        a_send_taken_back,
        a_refused_save,
        a_refused_save_of_a_draft_changed_later,
        a_refused_save_of_a_draft_changed_before,
        a_refused_save_of_a_draft_sent_elsewhere,
        a_refused_send_of_a_draft_sent_elsewhere,
        a_send_of_a_draft_sent_elsewhere,
        a_send_that_checks_first_of_a_draft_changed_elsewhere,
        a_send_for_another_device_that_checks_first,
        a_send_that_checks_first,
        an_archived_message,
        a_message_that_is_gone,
    ];
    assert!(failed.is_empty(), "failed: {failed:?}");
}
