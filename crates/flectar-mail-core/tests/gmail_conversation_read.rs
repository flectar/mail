//! What changes here while a conversation downloads, against a local Gmail
//! server whose list of the conversation is older than the change.
//!
//! This file keeps to one test, as `support/gmail.rs` explains, which goes
//! through every case and names those that failed.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::models::{
    Address, DownloadPolicy, QueueSendArgs, SaveDraftArgs, View, now_ms,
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
            attachments: Vec::new(),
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
    assert!(case.core.send_now(send).await.unwrap());
    let sent = tokio::time::timeout(LONG, case.core.wait_for_send(send));
    sent.await.expect("the send waits").unwrap();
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

/// The same, but Gmail's answer never comes, and the first search for the
/// sent reply fails too: a later try finds it.
async fn a_send_without_an_answer() {
    let case = Case::start().await;
    let draft = case.uploaded().await;
    let (made, sent) = oneshot::channel();
    let (lost, late) = oneshot::channel::<()>();
    case.gmail().late_answer = Some(("/drafts/send", made, late));
    let send = case.send(draft, None).await;
    assert!(case.core.send_now(send).await.unwrap());
    let sent = tokio::time::timeout(LONG, sent);
    sent.await.expect("the send waits").unwrap();
    let release = case.read().await;
    case.answer(release).await;
    case.gmail().failing = Some("/messages");
    drop(lost);
    wait_for("found the sent reply", async || {
        let rows = case.rows().await;
        rows.contains(&(draft, Some("offer2-sent".into()), false))
    })
    .await;

    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let calls = case.gmail().calls.clone();
    let sends = calls.iter().filter(|call| *call == "send offer2");
    assert_eq!(sends.count(), 1, "{calls:?}");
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
    case.gmail().write("offer2", THEIRS);
    sync(&case.core).await;
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!((rows[1].0, rows[1].2), (draft, true));

    assert!(case.core.send_now(send).await.unwrap());
    let sent = tokio::time::timeout(LONG, case.core.wait_for_send(send));
    sent.await.expect("the send waits").unwrap();
    let rows = case.rows().await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1], (draft, Some("offer2-sent".into()), false));
    let calls = case.gmail().calls.clone();
    assert_eq!(calls, ["create offer2", "update offer2", "send offer2"]);
    assert!(case.gmail().drafts["offer2"].mime.contains("First"));
    assert!(subjects(&case.core, View::Drafts).await.is_empty());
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
        a_send_without_an_answer,
        a_new_message,
        a_discarded_draft,
        an_upload_whose_answer_is_late,
        a_save_that_waits_for_a_draft_changed_elsewhere,
        a_save_that_waits_over_a_pass,
        a_scheduled_send_of_a_draft_changed_elsewhere,
        a_message_that_is_gone,
    ];
    assert!(failed.is_empty(), "failed: {failed:?}");
}
