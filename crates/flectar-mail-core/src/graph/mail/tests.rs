use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::exchange::changes::ItemUpdate;
use crate::exchange::mail::Delta;
use crate::graph::test_server::{MockGraph, Response as Reply};
use crate::oauth::redirect::LoopbackRedirectBroker;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

async fn mailbox(replies: Vec<Reply>) -> (tempfile::TempDir, MockGraph, Mail) {
    let dir = tempfile::tempdir().unwrap();
    let tokens = TokenProvider::new(
        Arc::new(DevelopmentFileCredentialStore::new(
            dir.path().join("credentials.json"),
        )),
        Arc::new(LoopbackRedirectBroker::default()),
    );
    let mock = MockGraph::start(replies).await;
    mock.sign_in(&tokens, 1).await;
    (dir, mock, Mail::new(1, tokens))
}

fn status(status: u16) -> Reply {
    Reply {
        status,
        body: json!({"error":{"message":"private response"}}),
    }
}

#[tokio::test]
async fn continuations_must_be_unambiguous_and_stay_on_graph() {
    let url = "https://graph.microsoft.com/v1.0/me/mailFolders/delta?opaque";
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"value":[], "@odata.nextLink":"https://example.com/?secret"})),
        Reply::json(json!({"value":[], "@odata.deltaLink":"https://graph.microsoft.com@example.com/v1.0/secret"})),
        Reply::json(json!({"value":[], "@odata.nextLink":url, "@odata.deltaLink":url})),
        Reply::json(json!({"value":[], "@odata.nextLink":url})),
        Reply::json(json!({"value":[]})),
        status(410),
        Reply { status: 400, body: json!({"error":{"code":"SyncStateNotFound"}}) },
    ]).await;
    assert!(
        mail.folders(Some("https://example.com/v1.0/secret"))
            .await
            .is_err()
    );
    assert!(mail.mime("..", MAX_MESSAGE_BYTES).await.is_err());
    for cursor in [None, None, None, Some(url), None] {
        assert!(mail.folders(cursor).await.is_err());
    }
    for _ in 0..2 {
        assert!(matches!(mail.folders(Some(url)).await, Ok(Delta::Expired)));
    }
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 7);
    assert!(
        requests
            .iter()
            .all(|r| r.method == "GET" && r.path.starts_with("/v1.0/me/mailFolders/delta?"))
    );
}

#[tokio::test]
async fn delta_cursors_are_bound_to_the_folder_and_collection_before_use_or_storage() {
    let wrong = "https://graph.microsoft.com/v1.0/me/mailFolders/AbC/messages/delta?old";
    let tree = "https://graph.microsoft.com/v1.0/me/mailFolders/delta?opaque";
    let valid =
        "https://graph.microsoft.com/v1.0/me/mailFolders('a%2Fb%3D')/messages/delta?$skiptoken=%2B";
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"value":[], "@odata.nextLink":wrong})),
        Reply::json(json!({"value":[], "@odata.deltaLink":valid})),
    ])
    .await;
    assert!(mail.folders(Some(wrong)).await.is_err());
    assert!(mail.messages("AbC", Some(tree)).await.is_err());
    assert!(mail.messages("abc", Some(wrong)).await.is_err());
    assert!(mail.messages("abc", None).await.is_err());
    assert!(matches!(
        mail.messages("a/b=", Some(valid)).await,
        Ok(Delta::Page(_))
    ));
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1].path,
        valid.strip_prefix("https://graph.microsoft.com").unwrap()
    );
}

#[tokio::test]
async fn partial_folder_changes_resolve_the_parent_before_advancing_the_cursor() {
    let cursor = "https://graph.microsoft.com/v1.0/me/mailFolders/delta?opaque";
    let changes = || {
        Reply::json(json!({
            "value":[{"id":"a/b","displayName":"Team"},{"id":"gone"}],
            "@odata.deltaLink":cursor
        }))
    };
    let (_dir, mut mock, mail) = mailbox(vec![
        changes(),
        Reply::json(json!({"id":"other","displayName":"Wrong","parentFolderId":"root"})),
        changes(),
        Reply::json(
            json!({"id":"a/b","displayName":"Team","parentFolderId":"work","isHidden":true}),
        ),
        status(404),
    ])
    .await;
    assert!(mail.folders(None).await.is_err());
    let Delta::Page(page) = mail.folders(None).await.unwrap() else {
        panic!("no page");
    };
    assert_eq!(page.state, cursor);
    let folder = page.changes[0].1.as_ref().unwrap();
    assert_eq!(folder.parent_id.as_deref(), Some("work"));
    assert!(folder.hidden);
    assert_eq!(page.changes[1], ("gone".into(), None));
    let requests = mock.finish().await;
    assert!(requests[3].path.starts_with("/v1.0/me/mailFolders/a%2Fb?"));
    assert!(requests[3].path.contains("parentFolderId"));
}

#[tokio::test]
async fn partial_delta_gets_current_properties_and_treats_a_lost_item_as_removed() {
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({
            "value":[{"id":"a/b","@removed":{"reason":"deleted"}},{"id":"a/b","isRead":true},{"id":"gone"}],
            "@odata.deltaLink":"https://graph.microsoft.com/v1.0/me/mailFolders/inbox/messages/delta?opaque"
        })),
        Reply::json(json!({
            "id":"a/b","parentFolderId":"inbox","isRead":true,"isDraft":false,"hasAttachments":false,
            "subject":"Current","internetMessageId":"<a@example.com>",
            "replyTo":[{"emailAddress":{"address":"team@example.com"}}],
            "internetMessageHeaders":[{"name":"From","value":"Alex <alex@example.com>\r\nBcc: other@example.com"},
                {"name":"To:\nBcc","value":"untrusted@example.com"}]
        })),
        status(404),
    ]).await;
    let Delta::Page(data) = mail.messages("inbox", None).await.unwrap() else {
        panic!("no page")
    };
    assert_eq!(data.page.changes.len(), 2);
    let item = &data.items["a/b"];
    assert_eq!(item.subject.as_deref(), Some("Current"));
    assert_eq!(item.headers().reply_to[0].email, "team@example.com");
    assert!(item.is_read);
    assert!(!item.transport_headers.as_ref().unwrap().contains("\nBcc:"));
    assert!(
        matches!(&data.page.changes[1], crate::exchange::mail::ItemChange::Deleted { id } if id == "gone")
    );
    let requests = mock.finish().await;
    assert!(requests[1].path.starts_with("/v1.0/me/messages/a%2Fb?"));
    assert!(requests[1].path.contains("internetMessageHeaders"));
    assert!(
        requests
            .iter()
            .take(2)
            .all(|request| request.path.contains("replyTo"))
    );
}

#[tokio::test]
async fn message_and_folder_changes_target_the_signed_in_mailbox() {
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"id":"child","displayName":"Team","parentFolderId":"parent"})),
        status(200),
        status(200),
        status(200),
        Reply::json(json!({"id":"id"})),
        Reply::json(json!({"id":"id","parentFolderId":"child"})),
        status(204),
        status(404),
        status(204),
    ])
    .await;
    assert_eq!(
        mail.create_folder(Some("parent"), "Team")
            .await
            .unwrap()
            .ews_id,
        "child"
    );
    mail.rename_folder("child", "Work").await.unwrap();
    mail.update("id", ItemUpdate::Read(true)).await.unwrap();
    mail.update("id", ItemUpdate::Flagged(true)).await.unwrap();
    assert_eq!(mail.move_message("id", "child").await.unwrap(), "id");
    assert_eq!(mail.delete_permanently("child", "id").await.unwrap(), None);
    mail.delete_draft("draft").await.unwrap();
    mail.delete_folder("child").await.unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests[0].path, "/v1.0/me/mailFolders/parent/childFolders");
    assert_eq!(requests[1].body["displayName"], "Work");
    assert_eq!(
        requests[2].body,
        json!({"isRead":true,"isReadReceiptRequested":false})
    );
    assert_eq!(requests[3].body["flag"]["flagStatus"], "flagged");
    assert_eq!(requests[4].body["destinationId"], "child");
    assert!(requests[5].path.starts_with("/v1.0/me/messages/id?"));
    assert_eq!(
        requests[6].path,
        "/v1.0/me/mailFolders/child/messages/id/permanentDelete"
    );
    assert_eq!(
        requests[7].path,
        "/v1.0/me/mailFolders/drafts/messages/draft"
    );
    assert_eq!(requests[8].path, "/v1.0/me/mailFolders/child");
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        [
            "POST", "PATCH", "PATCH", "PATCH", "POST", "GET", "POST", "DELETE", "DELETE"
        ]
    );
    for r in requests {
        assert!(r.headers.contains("IdType=\"ImmutableId\""));
        assert!(r.headers.contains(&format!("Bearer {}", mock.token)));
    }
}

#[tokio::test]
async fn permanent_delete_needs_a_confirmed_message_and_parent() {
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"id":"wrong","parentFolderId":"junk"})),
        Reply::json(json!({"id":"id"})),
        status(403),
        status(404),
        Reply::json(json!({"id":"id","parentFolderId":"Junk"})),
        Reply {
            status: 404,
            body: json!({"error":{"code":"ErrorItemNotFound"}}),
        },
    ])
    .await;
    for _ in 0..4 {
        assert!(mail.delete_permanently("junk", "id").await.is_err());
    }
    // Both message and folder IDs are case sensitive.
    assert_eq!(
        mail.delete_permanently("junk", "id")
            .await
            .unwrap()
            .as_deref(),
        Some("Junk")
    );
    assert_eq!(mail.delete_permanently("junk", "id").await.unwrap(), None);
    let requests = mock.finish().await;
    assert!(
        requests
            .iter()
            .all(|r| r.method == "GET" && r.path.contains("parentFolderId"))
    );
}

#[tokio::test]
async fn a_scoped_404_does_not_confirm_permanent_deletion() {
    let present = || Reply::json(json!({"id":"m/1","parentFolderId":"f/1"}));
    let (_dir, mut mock, mail) = mailbox(vec![present(), status(404), present()]).await;
    assert!(mail.delete_permanently("f/1", "m/1").await.is_err());
    let requests = mock.finish().await;
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(
        requests[1].path,
        "/v1.0/me/mailFolders/f%2F1/messages/m%2F1/permanentDelete"
    );
    assert_eq!(requests[2].method, "GET");
}

#[tokio::test]
async fn bulk_writes_stay_in_their_folder_and_recheck_the_shrinking_set() {
    let one = || Reply::json(json!({"value":[{"id":"other"}]}));
    let empty = || Reply::json(json!({"value":[]}));
    let (_dir, mut mock, mail) = mailbox(vec![
        one(),
        status(200),
        empty(),
        one(),
        status(404),
        empty(),
    ])
    .await;
    mail.mark_folder_read("inbox", 1000).await.unwrap();
    mail.empty_trash().await.unwrap();
    let requests = mock.finish().await;
    assert!(
        requests[0]
            .path
            .contains("isRead+eq+false+and+receivedDateTime+lt+1970-01-01T00%3A00%3A01.000Z")
    );
    assert_eq!(requests[0].path, requests[2].path);
    assert_eq!(requests[1].method, "PATCH");
    assert_eq!(
        requests[1].path,
        "/v1.0/me/mailFolders/inbox/messages/other"
    );
    assert_eq!(requests[4].method, "DELETE");
    assert_eq!(
        requests[4].path,
        "/v1.0/me/mailFolders/deleteditems/messages/other"
    );
}

#[tokio::test]
async fn send_uses_the_original_mime_and_does_not_repeat_an_uncertain_submission() {
    let (_dir, mut mock, mail) =
        mailbox(vec![status(202), status(503), status(429), status(403)]).await;
    let raw = b"To: dana@example.com\r\nBcc: ana@example.com\r\nSubject: test\r\n\r\nbody\r\n";
    let calls = AtomicUsize::new(0);
    let before = || -> crate::smtp::BeforeEnd {
        calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    };
    let cancel = || -> crate::smtp::BeforeEnd { Box::pin(async { Err(CoreError::Offline) }) };
    assert!(matches!(
        mail.send(raw, &cancel).await,
        Err(CoreError::Offline)
    ));
    assert!(matches!(
        mail.send(&vec![0; 3 * 1024 * 1024 + 1], &before).await,
        Err(CoreError::ExchangeRefused(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    mail.send(raw, &before).await.unwrap();
    assert!(matches!(
        mail.send(raw, &before).await,
        Err(CoreError::SendUncertain(_))
    ));
    assert!(
        matches!(mail.send(raw, &before).await, Err(CoreError::RateLimited{ retry_after: Some(delay), .. }) if delay.as_secs() == 37)
    );
    let refusal = mail.send(raw, &before).await.unwrap_err();
    assert!(matches!(refusal, CoreError::ExchangeRefused(_)));
    assert!(!refusal.to_string().contains("private response"));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    for r in mock.finish().await {
        assert_eq!(r.method, "POST");
        assert_eq!(r.path, "/v1.0/me/sendMail");
        assert!(
            r.headers
                .to_ascii_lowercase()
                .contains("content-type: text/plain")
        );
        assert_eq!(STANDARD.decode(r.body.as_str().unwrap()).unwrap(), raw);
    }
}

#[tokio::test]
async fn rejection_of_a_stale_token_retries_only_with_the_replacement() {
    let (_dir, mut expired, mail) = mailbox(vec![status(401)]).await;
    let mut fresh = MockGraph::start(vec![status(202)]).await;
    let calls = AtomicUsize::new(0);
    // Another worker rotates the credential after this request is built.
    let before = || -> crate::smtp::BeforeEnd {
        calls.fetch_add(1, Ordering::SeqCst);
        let tokens = mail.tokens.clone();
        let replacement = fresh.token.clone();
        Box::pin(async move {
            tokens
                .store_initial(
                    1,
                    replacement,
                    Some(3600),
                    Some("test-refresh".into()),
                    "11111111-2222-4333-8444-555555555555".into(),
                    None,
                )
                .await
        })
    };
    mail.send(b"To: jo@example.com\r\n\r\nMessage", &before)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let first = expired.finish().await;
    let second = fresh.finish().await;
    assert_eq!(first[0].body, second[0].body);
    assert!(
        first[0]
            .headers
            .contains(&format!("Bearer {}", expired.token))
    );
    assert!(
        second[0]
            .headers
            .contains(&format!("Bearer {}", fresh.token))
    );
}

#[tokio::test]
async fn a_background_mime_limit_does_not_prevent_a_later_open() {
    let raw = "From: jo@example.com\r\n\r\nMessage";
    let (_dir, mut mock, mail) =
        mailbox(vec![Reply::json(json!(raw)), Reply::json(json!(raw))]).await;
    assert!(matches!(
        mail.mime("body", 8).await,
        Err(CoreError::ResponseTooLarge { max_bytes: 8, .. })
    ));
    assert_eq!(
        mail.mime("body", MAX_MESSAGE_BYTES).await.unwrap(),
        raw.as_bytes()
    );
    assert_eq!(mock.finish().await.len(), 2);
}

#[tokio::test]
async fn shared_mailbox_uses_the_delegates_separate_grant_and_never_targets_me() {
    let (_dir, mut personal, mail) = mailbox(vec![Reply::json(json!({"id":"personal"}))]).await;
    let mut shared = MockGraph::start(vec![
        Reply::json(json!({"id":"shared"})),
        status(200),
        status(202),
    ])
    .await;
    mail.tokens
        .cache_test_shared_graph_token(1, &shared.token)
        .await;
    let delegated = Mail::shared(
        1,
        Owner::Account(2),
        "team@example.com",
        mail.tokens.clone(),
    )
    .unwrap();
    assert!(delegated.folders(Some(
        "https://graph.microsoft.com/v1.0/users('other%40example.com')/mailFolders/delta?opaque"
    )).await.is_err());
    assert!(
        delegated
            .folders(Some(
                "https://graph.microsoft.com/v1.0/me/mailFolders/delta?opaque"
            ))
            .await
            .is_err()
    );
    assert_eq!(delegated.folder_id("inbox").await.unwrap(), "shared");
    delegated
        .update("id", ItemUpdate::Read(false))
        .await
        .unwrap();
    let before = || -> crate::smtp::BeforeEnd { Box::pin(async { Ok(()) }) };
    delegated
        .send(
            b"From: team@example.com\r\nTo: jo@example.com\r\n\r\nHello",
            &before,
        )
        .await
        .unwrap();
    mail.tokens.invalidate_rejected(1, &shared.token).await;
    assert_eq!(mail.folder_id("inbox").await.unwrap(), "personal");
    let requests = shared.finish().await;
    assert!(
        requests
            .iter()
            .all(|request| request.path.starts_with("/v1.0/users/team@example.com/"))
    );
    assert_eq!(requests[2].path, "/v1.0/users/team@example.com/sendMail");
    assert!(personal.finish().await[0].path.starts_with("/v1.0/me/"));
}

fn with_files() -> (String, Vec<u8>, Upload) {
    use crate::mime::{OutgoingAttachment, OutgoingMessage};
    use crate::models::{Address, Importance};
    let address = |email: &str| Address {
        email: email.into(),
        name: None,
    };
    let file = |name: &str, bytes: Vec<u8>| OutgoingAttachment {
        filename: name.into(),
        mime_type: "application/octet-stream".into(),
        bytes,
    };
    let (id, raw, upload) = prepare(OutgoingMessage {
        from: address("ana@example.com"),
        reply_to: None,
        to: &[address("jo@example.com")],
        cc: &[],
        bcc: &[address("hidden@example.com")],
        subject: "Documents",
        body_text: "Review",
        body_html: None,
        in_reply_to: Some("<earlier@example.com>"),
        references: &[],
        message_id: None,
        message_id_domain: "example.com",
        receipt_to: &[],
        importance: Importance::Normal,
        attachments: vec![
            file("small.bin", vec![2, 3]),
            file("large.bin", vec![0xff; MAX_MIME + 1]),
        ],
    })
    .unwrap();
    (id, raw, upload.unwrap())
}

fn created(body: Value) -> Reply {
    Reply { status: 201, body }
}

#[tokio::test]
async fn large_files_use_the_draft_then_ordered_ranges_without_forwarding_bearer_auth() {
    let (id, raw, upload) = with_files();
    let (_dir, mut mock, mail) = mailbox(vec![
        created(json!({"id":"draft","isDraft":true})),
        created(json!({"id":"small"})),
        created(
            json!({"uploadUrl":"https://outlook.office.com/api/v2.0/session?authtoken=opaque"}),
        ),
        Reply::json(json!({"nextExpectedRanges":["2097152"]})),
        created(json!({})),
        status(202),
    ])
    .await;
    assert!(matches!(
        mail.create_upload_draft(b"changed by mail protection", &upload)
            .await,
        Err(CoreError::ExchangeRefused(_))
    ));
    let draft = mail.create_upload_draft(&raw, &upload).await.unwrap();
    let calls = AtomicUsize::new(0);
    let before = || -> crate::smtp::BeforeEnd {
        calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    };
    mail.upload_and_send(&draft, &upload, &before)
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let requests = mock.finish().await;
    assert_eq!(requests[0].path, "/v1.0/me/messages");
    let body = STANDARD.decode(requests[0].body.as_str().unwrap()).unwrap();
    let mime = crate::mime::parse_message(&body).unwrap();
    assert_eq!(
        mime.headers.message_id.as_deref(),
        Some(id.trim_matches(['<', '>']))
    );
    assert!(mime.attachments.is_empty());
    assert_eq!(mime.headers.bcc[0].email, "hidden@example.com");
    assert_eq!(requests[1].body["contentBytes"], "AgM=");
    assert_eq!(
        requests[2].path,
        "/v1.0/me/messages/draft/attachments/createUploadSession"
    );
    assert_eq!(requests[2].body["AttachmentItem"]["size"], 3145729);
    for (request, range) in requests[3..5].iter().zip(["0-2097151", "2097152-3145728"]) {
        assert_eq!(request.method, "PUT");
        assert_eq!(request.path, "/api/v2.0/session?authtoken=opaque");
        let headers = request.headers.to_ascii_lowercase();
        assert!(!headers.contains("authorization:"));
        assert!(headers.contains(&format!("content-range: bytes {range}/3145729")));
        assert!(
            STANDARD
                .decode(request.body.as_str().unwrap())
                .unwrap()
                .iter()
                .all(|n| *n == 0xff)
        );
    }
    assert_eq!(requests[5].path, "/v1.0/me/messages/draft/send");
}

#[tokio::test]
async fn an_untrusted_session_or_wrong_offset_cannot_get_a_file_or_trigger_submission() {
    let (_, _, upload) = with_files();
    let (_dir, mut mock, mail) = mailbox(vec![
        status(201),
        created(json!({"uploadUrl":"https://outlook.office.com.bad.example/api/upload?secret"})),
        status(201),
        created(json!({"uploadUrl":"https://outlook.office.com/api/upload?secret"})),
        Reply::json(json!({"nextExpectedRanges":["1"]})),
    ])
    .await;
    let before = || -> crate::smtp::BeforeEnd { panic!("submission before confirmed upload") };
    for _ in 0..2 {
        let error = mail
            .upload_and_send("draft", &upload, &before)
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("secret"));
    }
    let requests = mock.finish().await;
    assert_eq!(requests.iter().filter(|r| r.method == "PUT").count(), 1);
}
