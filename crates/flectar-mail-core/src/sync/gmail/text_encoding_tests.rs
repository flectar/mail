//! Mail that names no encoding, or the wrong one: Gmail converts its text to
//! UTF-8 and leaves U+FFFD in place of what it couldn't convert.

use super::label_list_tests::signed_in;
use super::search_tests::{Request, stand_in};
use super::*;
use crate::models::TextRepair;
use std::sync::{Arc, Mutex};

const TEXT: &str = "Dzień dobry, przesyłam zaległą fakturę za styczeń. Proszę o potwierdzenie, \
                    że wszystko się zgadza, i życzę miłego dnia.";

/// The message as it was sent, in Windows-1250 without saying so.
fn original() -> Vec<u8> {
    let raw = |text: &str| encoding_rs::WINDOWS_1250.encode(text).0.into_owned();
    [
        b"From: ".as_slice(),
        &raw("Łucja"),
        b" <lucja@example.pl>\r\nTo: me@test.dev\r\nSubject: ",
        &raw("Zaległa płatność"),
        b"\r\nMessage-ID: <bill@example.pl>\r\nContent-Type: text/plain\r\n\r\n",
        &raw(TEXT),
    ]
    .concat()
}

/// The message as Gmail gives it, of `size`, which came `ago` before now.
fn resource(size: i64, ago: Duration) -> Value {
    let lost = |text: &str| -> String {
        text.chars()
            .map(|letter| {
                if letter.is_ascii() {
                    letter
                } else {
                    '\u{fffd}'
                }
            })
            .collect()
    };
    json!({
        "id": "bill", "threadId": "thread-bill", "labelIds": ["INBOX"],
        "internalDate": (now_ms() - ago.as_millis() as i64).to_string(),
        "sizeEstimate": size, "snippet": "Bill",
        "payload": {
            "partId": "", "mimeType": "text/plain", "filename": "",
            "headers": [
                {"name": "From", "value": lost("Łucja <lucja@example.pl>")},
                {"name": "To", "value": "me@test.dev"},
                {"name": "Subject", "value": lost("Zaległa płatność")},
                {"name": "Message-ID", "value": "<bill@example.pl>"},
                {"name": "Content-Type", "value": "text/plain"},
            ],
            "body": {"size": 200, "data": URL_SAFE_NO_PAD.encode(lost(TEXT))},
        }
    })
}

struct Fixture {
    _dir: tempfile::TempDir,
    ctx: SyncCtx,
    config: AccountConfig,
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

async fn fixture() -> Fixture {
    let (dir, ctx, config) = signed_in().await;
    let (origin, requests) = stand_in(|_| {
        (
            "application/json".into(),
            json!({"id": "bill", "raw": URL_SAFE_NO_PAD.encode(original())}).to_string(),
        )
    })
    .await;
    Fixture {
        _dir: dir,
        ctx,
        config,
        base: format!("{origin}/gmail/v1/users/me"),
        requests,
    }
}

impl Fixture {
    async fn list(&self, resource: &Value) {
        store_resources(
            &self.ctx,
            &self.config,
            std::slice::from_ref(resource),
            None,
            Listed::Part,
            false,
            None,
            Arrivals::None,
        )
        .await
        .unwrap();
    }

    /// Read the message's body, `asked` when someone opened it. Returns how
    /// often its original was fetched so far, whether its body is to be read
    /// again, and the message.
    async fn read(
        &self,
        resource: &Value,
        asked: bool,
    ) -> (usize, bool, crate::models::MessageDetail) {
        let api = GmailApi::new(self.ctx.clone(), self.config.clone()).unwrap();
        let body = hydrate_at(&self.ctx, &self.config, &api, &self.base, resource, asked)
            .await
            .unwrap();
        store_hydrated_body(&self.ctx, &self.config, "bill".into(), body)
            .await
            .unwrap();
        let (again, detail) = self
            .ctx
            .db
            .read(|conn| {
                let id = repo::messages::by_gm_msgid(conn, 1, "bill")?.unwrap().id;
                let again = repo::messages::body_to_read_again(conn, id)?.is_some();
                Ok((again, repo::messages::detail(conn, id)?))
            })
            .await
            .unwrap();
        (self.requests.lock().unwrap().len(), again, detail)
    }
}

fn assert_reads_right(detail: &crate::models::MessageDetail) {
    assert_eq!(detail.subject, "Zaległa płatność");
    assert_eq!(detail.from.name.as_deref(), Some("Łucja"));
    assert_eq!(detail.text_body.as_deref().map(str::trim), Some(TEXT));
}

#[tokio::test]
async fn new_mail_gmail_lost_letters_of_is_read_from_its_original() {
    let fixture = fixture().await;
    let resource = resource(2_000, Duration::from_secs(60));
    fixture.list(&resource).await;
    let (fetched, again, detail) = fixture.read(&resource, false).await;
    assert_eq!((fetched, again), (1, false));
    assert_reads_right(&detail);

    // Listed again, it keeps what its original says.
    fixture.list(&resource).await;
    let (_, _, detail) = fixture.read(&resource, false).await;
    assert_reads_right(&detail);
}

#[tokio::test]
async fn older_mail_gmail_lost_letters_of_waits_until_it_is_opened() {
    let fixture = fixture().await;
    let resource = resource(2_000, Duration::from_secs(3 * 24 * 60 * 60));
    fixture.list(&resource).await;
    let (fetched, again, detail) = fixture.read(&resource, false).await;
    assert_eq!((fetched, again), (0, true));
    assert!(detail.subject.contains('\u{fffd}'));
    assert_eq!(detail.text_repair, TextRepair::Offered);

    let (fetched, _, detail) = fixture.read(&resource, true).await;
    assert_eq!(fetched, 1);
    assert_reads_right(&detail);
}

#[tokio::test]
async fn a_large_message_gmail_lost_letters_of_waits_for_a_repair() {
    let fixture = fixture().await;
    let resource = resource(
        DownloadPolicy::LARGEST_ATTACHMENT + 1,
        Duration::from_secs(60),
    );
    fixture.list(&resource).await;
    let (fetched, again, detail) = fixture.read(&resource, true).await;
    assert_eq!((fetched, again), (0, false));
    assert_eq!(detail.text_repair, TextRepair::Offered);

    let id = detail.id;
    fixture
        .ctx
        .db
        .write(move |conn| repo::text_readings::set_repaired(conn, id, true))
        .await
        .unwrap();
    let (fetched, _, detail) = fixture.read(&resource, true).await;
    assert_eq!(fetched, 1);
    assert_reads_right(&detail);
    // The original reads right as it is, so there is nothing to take back.
    assert_eq!(detail.text_repair, TextRepair::None);
}
