//! The user sends Gmail drafts with a file that the app encrypts or signs,
//! against a local Gmail server. In Sent, each message shows its text and its
//! file, not the encrypted or signed form that went out. Skipped without
//! GnuPG. This file keeps to one test, as `support/gmail.rs` explains, and it
//! points GnuPG at a test keyring through the process environment.
#![cfg(all(desktop, unix, not(target_vendor = "apple")))]

use flectar_mail_core::Core;
use flectar_mail_core::mail_security::MailSecurity;
use flectar_mail_core::models::{
    Address, DraftAttachmentIn, MessageDetail, QueueSendArgs, SaveDraftArgs, View,
};
use gmail_support::{Gmail, start_core, start_gmail, subjects, sync, trust_server};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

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

/// A new draft to `buyer@shop.example` with the file at `file`, as the
/// composer saves it.
fn draft(subject: &str, text: &str, file: &Path) -> SaveDraftArgs {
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
        attachments: vec![DraftAttachmentIn {
            file_path: file.to_str().unwrap().into(),
            filename: file.file_name().unwrap().to_str().unwrap().into(),
            mime_type: None,
        }],
        request_read_receipt: false,
        importance: Default::default(),
    }
}

/// The user writes a draft with `file` and sends it. Returns its message in
/// Sent, as the user opens it.
async fn send(core: &Core, subject: &str, text: &str, file: &Path) -> MessageDetail {
    let draft = core.save_draft(draft(subject, text, file)).await.unwrap();
    sync(core).await;
    let args = QueueSendArgs {
        draft_id: draft,
        send_at: None,
        remind_at: None,
    };
    let queued = core.queue_send(args).await.unwrap();
    assert!(core.send_now(queued.action_id).await.unwrap());
    core.wait_for_send(queued.action_id).await.unwrap();
    let page = core.list_threads(View::Sent, None, None, None, None, (None, 10));
    let threads = page.await.unwrap().threads;
    let thread = threads.iter().find(|thread| thread.subject == subject);
    let thread = thread.unwrap_or_else(|| panic!("{subject} is not in Sent"));
    core.get_thread(thread.id).await.unwrap().messages.remove(0)
}

/// The names of the files that the message shows.
fn names(message: &MessageDetail) -> Vec<&str> {
    let files = message.attachments.iter().filter(|file| !file.is_inline);
    files.filter_map(|file| file.filename.as_deref()).collect()
}

#[test]
fn protected_sent_drafts_show_their_text_and_files() {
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
        sync(&core).await;
        let plan = dir.path().join("plan.pdf");
        let mut bytes = b"%PDF-1.7\r\n".to_vec();
        bytes.extend(0..=u8::MAX);
        std::fs::write(&plan, &bytes).unwrap();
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
        let secret = send(&core, "secret", "The plan is attached.", &plan).await;
        assert!(mime("secret").contains("multipart/encrypted"));
        assert!(!mime("secret").contains("The plan is attached."));

        // Then the user only signs it.
        security.require_encryption = false;
        core.set_mail_security(1, security).await.unwrap();
        let signed = send(&core, "signed", "The signed plan is attached.", &plan).await;
        assert!(mime("signed").contains("multipart/signed"));
        assert_eq!(subjects(&core, View::Sent).await, ["secret", "signed"]);

        // In Sent, each message shows its text and its file, which opens
        // with its bytes. No encrypted.asc or signature.asc shows.
        for (message, text) in [
            (secret, "The plan is attached."),
            (signed, "The signed plan is attached."),
        ] {
            let body = message.text_body.as_deref().unwrap_or_default();
            assert!(body.contains(text), "{body}");
            assert_eq!(names(&message), ["plan.pdf"], "{text}");
            let file = message.attachments.iter().find(|file| !file.is_inline);
            let opened = core.get_attachment(file.unwrap().id).await.unwrap();
            assert_eq!(std::fs::read(opened).unwrap(), bytes, "{text}");
        }
    });
}
