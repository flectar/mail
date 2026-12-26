//! The user sends Gmail drafts that the app encrypts or signs, against a local
//! Gmail server. In Sent, each message shows what went out, as Gmail has it:
//! an encrypted one its encrypted.asc, which opens through OpenPGP, and a
//! signed one its text and its files. A reply that comes in, which has the
//! thread read from Gmail again, changes none of it, and no file on the disk
//! holds what was encrypted. Skipped without GnuPG. This file keeps to one
//! test, as `support/gmail.rs` explains, and it points GnuPG at a test keyring
//! through the process environment.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use base64::{Engine, engine::general_purpose::STANDARD};
use flectar_mail_core::Core;
use flectar_mail_core::mail_security::MailSecurity;
use flectar_mail_core::models::{
    Address, DownloadPolicy, DraftAttachmentIn, MessageDetail, QueueSendArgs, SaveDraftArgs, View,
};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[path = "support/gmail.rs"]
mod gmail_support;

/// A test keyring. Its GnuPG daemons stop when it goes.
struct Keyring(tempfile::TempDir);

impl Keyring {
    fn gpg(&self, args: &[&str]) -> String {
        let output = Command::new("gpg")
            .arg("--batch")
            .arg("--homedir")
            .arg(self.0.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// A new key for `user` that signs and encrypts. Returns its fingerprint.
    fn key(&self, user: &str) -> String {
        let new_key = [
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-gen-key",
            user,
            "default",
            "default",
            "1d",
        ];
        self.gpg(&new_key);
        self.gpg(&["--with-colons", "--list-secret-keys", user])
            .lines()
            .find_map(|line| line.strip_prefix("fpr:"))
            .and_then(|rest| rest.split(':').find(|field| field.len() == 40))
            .unwrap()
            .to_owned()
    }
}

impl Drop for Keyring {
    fn drop(&mut self) {
        let _ = Command::new("gpgconf")
            .arg("--homedir")
            .arg(self.0.path())
            .args(["--kill", "all"])
            .output();
    }
}

/// A new draft to `buyer@shop.example` with `file`, as the composer saves it.
fn draft(subject: &str, text: &str, file: Option<&Path>) -> SaveDraftArgs {
    let attachments = file.into_iter().map(|file| DraftAttachmentIn {
        file_path: file.to_str().unwrap().into(),
        filename: file.file_name().unwrap().to_str().unwrap().into(),
        mime_type: None,
    });
    SaveDraftArgs {
        draft_id: None,
        account_id: 1,
        from: None,
        to: vec![Address {
            name: None,
            email: "buyer@shop.example".into(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.into(),
        body_text: text.into(),
        body_html: None,
        mode: "new".into(),
        in_reply_to_message_id: None,
        in_reply_to_header: None,
        attachments: attachments.collect(),
        request_read_receipt: false,
        importance: Default::default(),
    }
}

/// The user writes a draft with `file` and sends it.
async fn send(core: &Core, subject: &str, text: &str, file: Option<&Path>) {
    save_and_send(core, draft(subject, text, file)).await;
}

/// The user sends `draft` from the composer, which saves it first.
async fn save_and_send(core: &Core, draft: SaveDraftArgs) {
    let draft = core.save_draft(draft).await.unwrap();
    sync(core).await;
    let args = QueueSendArgs {
        draft_id: draft,
        send_at: None,
        remind_at: None,
    };
    let queued = core.queue_send(args).await.unwrap();
    assert!(core.send_now(queued.action_id).await.unwrap());
    core.wait_for_send(queued.action_id).await.unwrap();
}

/// The thread of `subject` in Sent.
async fn sent_thread(core: &Core, subject: &str) -> i64 {
    let page = core.list_threads(View::Sent, None, None, None, None, (None, 10));
    let threads = page.await.unwrap().threads;
    let thread = threads.iter().find(|thread| thread.subject == subject);
    thread
        .unwrap_or_else(|| panic!("{subject} is not in Sent"))
        .id
}

/// The user opens `thread` until each of its `count` messages is read from
/// Gmail, for 20 seconds at most.
async fn open(core: &Core, thread: i64, count: usize) -> Vec<MessageDetail> {
    let started = Instant::now();
    loop {
        let messages = core.get_thread(thread).await.unwrap().messages;
        let read = messages
            .iter()
            .all(|message| message.body_state == "cached");
        if read && messages.len() == count {
            return messages;
        }
        assert!(started.elapsed() < Duration::from_secs(20), "{messages:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The names of the files that the message shows.
fn names(message: &MessageDetail) -> Vec<&str> {
    let files = message.attachments.iter().filter(|file| !file.in_body);
    files.filter_map(|file| file.filename.as_deref()).collect()
}

/// `message` shows as its encrypted form alone, and opens through OpenPGP
/// with `text` and, when it has one, the file that `encoded` is the Base64 of.
async fn opens_decrypted(core: &Core, message: &MessageDetail, text: &str, encoded: Option<&str>) {
    assert_eq!(names(message), ["encrypted.asc"]);
    assert_eq!(message.text_body, None);
    let opened = core.open_openpgp_message(message.id).await.unwrap();
    assert!(opened.text.contains(text), "{}", opened.text);
    assert!(opened.status.contains("Decrypted"), "{}", opened.status);
    let mime = String::from_utf8(opened.mime).unwrap().replace("\r\n", "");
    assert!(encoded.is_none_or(|encoded| mime.contains(encoded)));
}

/// The texts and previews stored of the messages with `subject`.
async fn stored_texts(core: &Core, subject: &'static str) -> String {
    core.db
        .read(move |conn| {
            Ok(conn.query_row(
                "SELECT COALESCE(group_concat(
                     COALESCE(b.text_body, '') || COALESCE(b.html_body, '') || m.snippet), '')
                 FROM messages m LEFT JOIN message_bodies b ON b.message_id = m.id
                 WHERE m.subject = ?1",
                [subject],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
}

/// The files under `dir` that hold one of `secrets`, but for the databases.
fn holding(dir: &Path, secrets: &[&[u8]]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(holding(&path, secrets));
        } else if !path.to_str().unwrap().contains(".db") {
            let bytes = std::fs::read(&path).unwrap();
            let holds = |secret: &&[u8]| bytes.windows(secret.len()).any(|part| part == *secret);
            if secrets.iter().any(holds) {
                found.push(path);
            }
        }
    }
    found
}

#[test]
fn protected_sent_drafts_show_what_went_out() {
    if Command::new("gpg").arg("--version").output().is_err() {
        eprintln!("skipped: GnuPG is not installed");
        return;
    }
    let keyring = Keyring(tempfile::tempdir().unwrap());
    {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(keyring.0.path(), private).unwrap();
    }
    let mine = keyring.key("Me <me@gmail.example>");
    let buyers = keyring.key("Buyer <buyer@shop.example>");
    trust_server();
    // SAFETY: this binary holds this test alone, and no other thread runs
    // yet: the runtime starts below.
    unsafe { std::env::set_var("GNUPGHOME", keyring.0.path()) };
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let gmail = Arc::new(Mutex::new(Gmail::default()));
        let dir = tempfile::tempdir().unwrap();
        let core = start_core(dir.path(), start_gmail(gmail.clone()).await).await;
        // Bodies download when the user opens a thread, and not before.
        core.set_account_download(1, DownloadPolicy::Headers)
            .await
            .unwrap();
        sync(&core).await;
        let files = tempfile::tempdir().unwrap();
        let plan = files.path().join("plan.pdf");
        let secret = b"%PDF-1.7 the secret plan".repeat(2);
        std::fs::write(&plan, &secret).unwrap();
        let encoded = STANDARD.encode(&secret);
        let contract = files.path().join("contract.pdf");
        let mut bytes = b"%PDF-1.7\r\n".to_vec();
        bytes.extend(0..=u8::MAX);
        std::fs::write(&contract, &bytes).unwrap();
        let mime = |id: &str| {
            let gmail = gmail.lock().unwrap();
            let draft = gmail.drafts.get(id);
            let draft = draft.unwrap_or_else(|| panic!("{id}: {:?}", gmail.drafts.keys()));
            draft.mime.clone()
        };

        // The user signs and encrypts all mail of the account.
        let mut security = MailSecurity {
            signing_fingerprint: mine,
            sign_by_default: true,
            require_encryption: true,
            recipient_keys: BTreeMap::from([("buyer@shop.example".into(), buyers)]),
        };
        core.set_mail_security(1, security.clone()).await.unwrap();
        send(&core, "secret", "The plan is attached.", Some(&plan)).await;
        send(&core, "note", "The plan has no file.", None).await;
        for id in ["secret", "note"] {
            assert!(mime(id).contains("multipart/encrypted"), "{id}");
            assert!(!mime(id).contains("The plan"), "{id}");
        }
        // From the send on, no file on the disk holds what was encrypted.
        let secrets: [&[u8]; 4] = [
            &secret,
            &encoded.as_bytes()[..60],
            b"The plan is attached.",
            b"The plan has no file.",
        ];
        assert_eq!(holding(dir.path(), &secrets), Vec::<PathBuf>::new());

        // Nor what a draft from another Gmail app holds, which the composer
        // downloads: a file, and two images that the text shows. Gmail gives
        // the one without a name in the thread, and the others on their own.
        let picture = b"the secret picture";
        let drawing = b"the secret drawing";
        let shared = format!(
            "From: me@gmail.example\r\nTo: buyer@shop.example\r\nSubject: shared\r\n\
             Message-ID: <shared@gmail.example>\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
             --b\r\nContent-Type: text/html\r\n\r\n\
             <p>The plan is attached.</p><img src=\"cid:picture\"><img src=\"cid:drawing\">\r\n\
             --b\r\nContent-Type: image/png; name=\"picture.png\"\r\n\
             Content-Disposition: inline; filename=\"picture.png\"\r\n\
             Content-ID: <picture>\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n\
             --b\r\nContent-Type: image/png\r\nContent-ID: <drawing>\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n\
             --b\r\nContent-Type: application/pdf; name=\"plan.pdf\"\r\n\
             Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n--b--\r\n",
            STANDARD.encode(picture),
            STANDARD.encode(drawing),
        );
        gmail.lock().unwrap().write("shared", &shared);
        sync(&core).await;
        let page = core.list_threads(View::Drafts, None, None, None, None, (None, 10));
        let thread = page.await.unwrap().threads[0].id;
        let opened = open(&core, thread, 1).await;
        let mut composed = core.get_draft(opened[0].id).await.unwrap();
        assert_eq!(composed.attachments.len(), 1);
        let secrets = [&secrets[..], &[&picture[..], &drawing[..]]].concat();
        assert_eq!(holding(dir.path(), &secrets).len(), 3);
        // The composer saves from the same files each time, also when the
        // user moves the draft to the other account and back. Each move makes
        // a new draft.
        composed.from = None;
        for account_id in [1, 2, 1] {
            composed.account_id = account_id;
            composed.draft_id = Some(core.save_draft(composed.clone()).await.unwrap());
        }
        save_and_send(&core, composed).await;
        // The first move deleted the draft from the other app, so the one that
        // went out has its id.
        assert!(mime("shared").contains("multipart/encrypted"));
        let calls = gmail.lock().unwrap().calls.clone();
        let of_shared = calls.iter().filter(|call| call.contains(" shared"));
        assert_eq!(
            of_shared.collect::<Vec<_>>(),
            ["delete shared", "create shared", "send shared"]
        );
        assert_eq!(holding(dir.path(), &secrets), Vec::<PathBuf>::new());

        // Then the user only signs it.
        security.require_encryption = false;
        core.set_mail_security(1, security).await.unwrap();
        send(
            &core,
            "signed",
            "The contract is attached.",
            Some(&contract),
        )
        .await;
        assert!(mime("signed").contains("multipart/signed"));
        assert_eq!(
            subjects(&core, View::Sent).await,
            ["note", "secret", "shared", "signed"]
        );

        // The text of the draft stays until Gmail's copy is first read.
        for subject in ["secret", "note"] {
            let stored = stored_texts(&core, subject).await;
            assert!(stored.contains("The plan"), "{subject}: {stored}");
        }

        let mut threads = Vec::new();
        for subject in ["secret", "note", "signed"] {
            threads.push(sent_thread(&core, subject).await);
        }

        // The user opens each in Sent. Then a reply to each comes in, and the
        // user opens them again, which reads each thread from Gmail again.
        for count in [1, 2] {
            if count == 2 {
                let mut gmail = gmail.lock().unwrap();
                gmail.requests.clear();
                for id in ["secret", "note", "signed"] {
                    let reply = format!(
                        "From: buyer@shop.example\r\nTo: me@gmail.example\r\n\
                         Subject: Re: {id}\r\nMessage-ID: <re-{id}@shop.example>\r\n\
                         Content-Type: text/plain\r\n\r\nThank you.\r\n"
                    );
                    gmail.receive(&format!("re-{id}"), id, &reply);
                }
            }
            sync(&core).await;
            let mut opened = Vec::new();
            for thread in &threads {
                let messages = open(&core, *thread, count).await;
                let sent = messages.into_iter().find(|message| message.is_outgoing);
                opened.push(sent.unwrap());
            }
            let [secret, note, signed] = opened.try_into().unwrap();
            opens_decrypted(&core, &secret, "The plan is attached.", Some(&encoded)).await;
            opens_decrypted(&core, &note, "The plan has no file.", None).await;

            for subject in ["secret", "note"] {
                assert_eq!(stored_texts(&core, subject).await, "", "{subject}");
            }

            let text = signed.text_body.as_deref().unwrap_or_default();
            assert!(text.contains("The contract is attached."), "{text}");
            assert_eq!(names(&signed), ["contract.pdf", "signature.asc"]);
            let file = core.get_attachment(signed.attachments[0].id).await.unwrap();
            assert_eq!(std::fs::read(file).unwrap(), bytes);
        }
        let requests = gmail.lock().unwrap().requests.clone();
        for id in ["secret", "note", "signed"] {
            let read = format!("/threads/{id}?format=full");
            assert!(
                requests.iter().any(|request| request.contains(&read)),
                "{id}: {requests:?}"
            );
        }
        assert_eq!(holding(dir.path(), &secrets), Vec::<PathBuf>::new());
    });
}
