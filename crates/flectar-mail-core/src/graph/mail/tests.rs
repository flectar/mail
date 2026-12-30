use super::*;
use crate::accounts::credentials::DevelopmentFileCredentialStore;
use crate::exchange::changes::Marks;
use crate::exchange::mail::{Delta, ItemChange};
use crate::graph::test_server::{MockGraph, Pace, Response as Reply};
use crate::oauth::redirect::LoopbackRedirectBroker;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

async fn mailbox(replies: Vec<Reply>) -> (tempfile::TempDir, MockGraph, Mail) {
    signed_in(MockGraph::start(replies).await).await
}

/// A mailbox that waits a second where an account waits 30, or longer.
async fn slow_mailbox(replies: Vec<(Reply, Pace)>) -> (tempfile::TempDir, MockGraph, Mail) {
    let (dir, mock, mut mail) = signed_in(MockGraph::start_paced(replies).await).await;
    mail.set_wait(Duration::from_secs(1));
    (dir, mock, mail)
}

async fn signed_in(mock: MockGraph) -> (tempfile::TempDir, MockGraph, Mail) {
    let dir = tempfile::tempdir().unwrap();
    let tokens = TokenProvider::new(
        Arc::new(DevelopmentFileCredentialStore::new(
            dir.path().join("credentials.json"),
        )),
        Arc::new(LoopbackRedirectBroker::default()),
    );
    mock.sign_in(&tokens, 1).await;
    (dir, mock, Mail::new(1, tokens))
}

fn status(status: u16) -> Reply {
    Reply {
        status,
        body: json!({"error":{"message":"private response"}}),
    }
}

/// How the only one of several went.
fn only<T>(mut results: Vec<Result<T>>) -> Result<T> {
    assert_eq!(results.len(), 1);
    results.remove(0)
}

async fn delete(mail: &Mail, folder: &str, id: &str) -> Result<Option<String>> {
    only(mail.delete_permanently(folder, &[id.into()]).await?)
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
    assert!(mail.messages("AbC", Some(tree), false).await.is_err());
    assert!(mail.messages("abc", Some(wrong), false).await.is_err());
    assert!(mail.messages("abc", None, false).await.is_err());
    assert!(matches!(
        mail.messages("a/b=", Some(valid), false).await,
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
async fn the_newest_mail_goes_on_only_in_its_folder() {
    let next = "https://graph.microsoft.com/v1.0/me/mailFolders('abc')/messages?$skip=50";
    let mut row = json!({"id":"m","parentFolderId":"abc","isDraft":false,"isRead":true});
    row["hasAttachments"] = json!(false);
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"value":[row], "@odata.nextLink":next})),
        Reply::json(json!({"value":[]})),
        Reply::json(json!({"value":[], "@odata.nextLink":next})),
        status(404),
    ])
    .await;
    let page = mail.newest("abc", None).await.unwrap().unwrap();
    assert_eq!(page.items[0].id, "m");
    assert_eq!(page.next.as_deref(), Some(next));
    let last = mail.newest("abc", Some(next)).await.unwrap().unwrap();
    assert!(last.items.is_empty() && last.next.is_none());
    // Another folder's list, and the folder's changes, aren't more of it.
    assert!(mail.newest("AbC", Some(next)).await.is_err());
    let changes = "https://graph.microsoft.com/v1.0/me/mailFolders/abc/messages/delta?$skip=50";
    assert!(mail.newest("abc", Some(changes)).await.is_err());
    // One that isn't followed does no harm.
    assert!(mail.newest("AbC", None).await.is_ok());
    assert!(mail.newest("abc", None).await.unwrap().is_none());
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 4);
    assert!(
        requests[0]
            .path
            .ends_with("&%24orderby=receivedDateTime+desc&%24top=50"),
        "{}",
        requests[0].path
    );
}

#[tokio::test]
async fn a_message_without_a_good_answer_is_left_out_of_its_page() {
    let whole = |id: &str| json!({"id":id,"parentFolderId":"abc","isDraft":false,"isRead":true,"hasAttachments":false});
    let link = "https://graph.microsoft.com/v1.0/me/mailFolders/abc/messages/delta?opaque";
    let ids = ["denied", "refused", "slow", "faulty", "short", "gone"];
    let rows = || {
        let mut rows = ids.map(|id| json!({"id":id})).to_vec();
        rows.push(whole("whole"));
        // New, and then read.
        rows.extend([whole("twice"), json!({"id":"twice","isRead":true})]);
        rows
    };
    // Each is asked for once, and those the server has a fault with again.
    let answers = || {
        [
            status(403),
            status(400),
            status(500),
            status(500),
            Reply::json(json!({"id":"short"})),
            status(404),
            status(403),
            status(503),
            status(504),
            Reply::json(whole("slow")),
            status(500),
        ]
    };
    let page = || Reply::json(json!({"value":rows(), "@odata.deltaLink":link}));
    let mut replies = vec![page()];
    replies.extend(answers());
    replies.push(Reply::json(json!({"value":rows()})));
    replies.extend(answers());
    // A limit isn't about the message.
    replies.extend([page(), status(429)]);
    let (_dir, mut mock, mail) = mailbox(replies).await;
    let Delta::Page(read) = mail.messages("abc", None, false).await.unwrap() else {
        panic!("no page");
    };
    let named = |change: &ItemChange| match change {
        ItemChange::Created { id, .. } => id.clone(),
        ItemChange::Deleted { id } => format!("-{id}"),
        other => panic!("{other:?}"),
    };
    let changes = read.page.changes.iter().map(named).collect::<Vec<_>>();
    assert_eq!(changes, ["slow", "-gone", "whole", "twice"]);
    let left_out = ["denied", "refused", "short", "twice", "faulty"];
    assert_eq!(read.left_out, left_out);
    let newest = mail.newest("abc", None).await.unwrap().unwrap();
    let newest = newest.items.into_iter().map(|item| item.id);
    assert_eq!(newest.collect::<Vec<_>>(), ["slow", "whole", "twice"]);
    assert!(matches!(
        mail.messages("abc", None, false).await,
        Err(CoreError::RateLimited { .. })
    ));
    mock.finish().await;
}

#[tokio::test]
async fn a_large_page_is_asked_for_by_its_request() {
    let link = "https://graph.microsoft.com/v1.0/me/mailFolders/abc/messages/delta?opaque";
    let page = || Reply::json(json!({"value":[], "@odata.deltaLink":link}));
    let (_dir, mut mock, mail) = mailbox(vec![page(), page()]).await;
    for large in [true, false] {
        assert!(mail.messages("abc", Some(link), large).await.is_ok());
    }
    let requests = mock.finish().await;
    for (request, size) in requests.iter().zip([200, 50]) {
        let prefer = format!("IdType=\"ImmutableId\", odata.maxpagesize={size}\r\n");
        assert!(request.headers.contains(&prefer), "{}", request.headers);
    }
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
    let Delta::Page(data) = mail.messages("inbox", None, false).await.unwrap() else {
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
async fn creating_a_folder_recognizes_only_a_specific_name_conflict() {
    let (_dir, _mock, mail) = mailbox(vec![
        Reply {
            status: 409,
            body: json!({"error":{"code":"ErrorFolderExists"}}),
        },
        status(409),
        status(504),
    ])
    .await;
    assert!(
        matches!(mail.create_folder(None, "Plans").await, Err(CoreError::Other(reason)) if reason == crate::FOLDER_EXISTS)
    );
    assert!(matches!(
        mail.create_folder(None, "Plans").await,
        Err(CoreError::ExchangeRefused(_))
    ));
    assert!(matches!(
        mail.create_folder(None, "Plans").await,
        Err(CoreError::Network(_))
    ));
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
    let flagged = Marks {
        read: None,
        flagged: Some(true),
    };
    for marks in [Marks::READ, flagged] {
        let marked = mail.mark(&[("id".into(), marks)]).await.unwrap();
        only(marked).unwrap();
    }
    let moved = mail.move_messages(&["id".into()], "child").await.unwrap();
    assert_eq!(only(moved).unwrap(), "id");
    assert_eq!(delete(&mail, "child", "id").await.unwrap(), None);
    mail.delete_draft("drafts", "draft").await.unwrap();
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
        assert!(delete(&mail, "junk", "id").await.is_err());
    }
    // Both message and folder IDs are case sensitive.
    let parent = delete(&mail, "junk", "id").await.unwrap();
    assert_eq!(parent.as_deref(), Some("Junk"));
    assert_eq!(delete(&mail, "junk", "id").await.unwrap(), None);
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
    assert!(delete(&mail, "f/1", "m/1").await.is_err());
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
    mail.mark_folder_read("inbox", 1000, &mut Vec::new())
        .await
        .unwrap();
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

/// The answer to a batch, with the status and body for each of its requests.
fn answers(of: &[(usize, u16, Value)]) -> Reply {
    let responses = of
        .iter()
        .map(|(id, status, body)| json!({"id":id.to_string(),"status":status,"body":body}));
    Reply::json(json!({"responses": responses.collect::<Vec<_>>()}))
}

#[tokio::test]
async fn one_batch_marks_each_message_in_its_own_way() {
    // Graph answers in any order.
    let (_dir, mut mock, mail) = mailbox(vec![answers(&[
        (2, 204, Value::Null),
        (0, 200, json!({"id":"a/1"})),
        (1, 404, json!({"error":{"code":"ErrorItemNotFound"}})),
    ])])
    .await;
    let both = Marks {
        read: Some(false),
        flagged: Some(true),
    };
    let marks = [
        ("a/1".into(), Marks::READ),
        ("b".into(), both),
        ("c".into(), Marks::READ),
    ];
    let marked = mail.mark(&marks).await.unwrap();
    assert!(matches!(
        marked.as_slice(),
        [
            Ok(Marked::Done),
            Err(CoreError::NotFound(_)),
            Ok(Marked::Done)
        ]
    ));
    let requests = mock.finish().await;
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/v1.0/$batch");
    let sent = requests[0].body["requests"].as_array().unwrap();
    assert_eq!(sent.len(), 3);
    assert_eq!(
        sent[0],
        json!({
            "id":"0",
            "method":"PATCH",
            "url":"/me/messages/a%2F1",
            "headers":{
                "Prefer":"IdType=\"ImmutableId\", return=minimal",
                "Content-Type":"application/json"
            },
            "body":{"isRead":true,"isReadReceiptRequested":false}
        })
    );
    assert_eq!(
        sent[1]["body"],
        json!({"isRead":false,"flag":{"flagStatus":"flagged"}})
    );
}

#[tokio::test]
async fn a_limit_met_inside_a_batch_leaves_the_others_changed() {
    let limited =
        |id: &str, name: &str, wait: &str| json!({"id":id,"status":429,"headers":{name:wait}});
    let (_dir, mut mock, mail) = mailbox(vec![Reply::json(json!({"responses":[
        limited("0", "Retry-After", "3"),
        {"id":"1","status":201,"body":{"id":"b"}},
        limited("2", "retry-after", "21"),
    ]}))])
    .await;
    let ids = ["a", "b", "c"].map(String::from);
    let moved = mail.move_messages(&ids, "archive").await.unwrap();
    assert_eq!(moved[1].as_deref().unwrap(), "b");
    for limited in [&moved[0], &moved[2]] {
        assert!(
            matches!(limited, Err(CoreError::RateLimited{ retry_after: Some(wait), .. }) if wait.as_secs() == 21)
        );
    }
    let requests = mock.finish().await;
    let sent = &requests[0].body["requests"][2];
    assert_eq!(sent["url"], "/me/messages/c/move");
    assert_eq!(sent["body"], json!({"destinationId":"archive"}));
}

#[tokio::test]
async fn a_sign_in_rejected_inside_a_batch_is_renewed_for_the_next() {
    let (_dir, mut mock, mail) = mailbox(vec![answers(&[
        (0, 401, Value::Null),
        (1, 200, Value::Null),
    ])])
    .await;
    let refresh = format!("refresh-{}", mock.token);
    let (token, client) = (mock.token.clone(), "client".into());
    mail.tokens
        .store_initial(1, token, Some(3600), Some(refresh.clone()), client, None)
        .await
        .unwrap();
    crate::graph::test_server::grant(&refresh, "", Some("renewed"));
    let marks = ["a", "b"].map(|id| (id.to_owned(), Marks::READ));
    let marked = mail.mark(&marks).await.unwrap();
    assert!(matches!(
        marked.as_slice(),
        [Err(CoreError::Exchange(_)), Ok(Marked::Done)]
    ));
    mock.finish().await;
    assert_eq!(mail.token().await.unwrap(), "renewed");
}

#[tokio::test]
async fn a_batch_must_answer_each_request() {
    let (_dir, _mock, mail) = mailbox(vec![
        status(400),
        answers(&[(1, 200, Value::Null)]),
        answers(&[(0, 200, Value::Null), (7, 200, Value::Null)]),
        Reply::json(json!({"value":[]})),
    ])
    .await;
    let marks = ["a", "b"].map(|id| (id.to_owned(), Marks::READ));
    // It may be over one of them, so they are asked for again in smaller parts.
    assert!(matches!(
        mail.mark(&marks).await,
        Err(CoreError::Exchange(_))
    ));
    let marked = mail.mark(&marks).await.unwrap();
    assert!(matches!(
        marked.as_slice(),
        [Err(CoreError::Exchange(_)), Ok(Marked::Done)]
    ));
    for _ in 0..2 {
        assert!(mail.mark(&marks).await.is_err());
    }
}

#[tokio::test]
async fn many_are_deleted_only_in_their_folder() {
    let gone = || json!({"error":{"code":"ErrorItemNotFound"}});
    let there = |id: &str, folder: &str| json!({"id":id,"parentFolderId":folder});
    let (_dir, mut mock, mail) = mailbox(vec![
        answers(&[
            (0, 200, there("a", "trash")),
            (1, 200, there("b", "inbox")),
            (2, 404, gone()),
            (3, 200, there("d", "trash")),
            (4, 403, Value::Null),
        ]),
        answers(&[(0, 204, Value::Null), (1, 404, gone())]),
        // Moved in between.
        Reply::json(there("d", "inbox")),
    ])
    .await;
    let ids = ["a", "b", "c", "d", "e"].map(String::from);
    let deleted = mail.delete_permanently("trash", &ids).await.unwrap();
    let parents = deleted.iter().take(4).map(|it| it.as_ref().unwrap());
    let parents = parents.map(|it| it.as_deref()).collect::<Vec<_>>();
    assert_eq!(parents, [None, Some("inbox"), None, Some("inbox")]);
    assert!(matches!(deleted[4], Err(CoreError::ExchangeRefused(_))));
    let requests = mock.finish().await;
    let urls = |request: &crate::graph::test_server::Request| {
        let sent = request.body["requests"].as_array().unwrap().iter();
        let sent = sent.map(|it| {
            let (method, url) = (it["method"].as_str(), it["url"].as_str());
            format!("{} {}", method.unwrap(), url.unwrap())
        });
        sent.collect::<Vec<_>>()
    };
    assert_eq!(
        urls(&requests[0])[..2],
        [
            "GET /me/messages/a?$select=id,parentFolderId",
            "GET /me/messages/b?$select=id,parentFolderId"
        ]
    );
    assert_eq!(
        urls(&requests[1]),
        [
            "POST /me/mailFolders/trash/messages/a/permanentDelete",
            "POST /me/mailFolders/trash/messages/d/permanentDelete"
        ]
    );
    assert!(requests[2].path.starts_with("/v1.0/me/messages/d?"));
}

#[tokio::test]
async fn a_folder_changes_twenty_messages_at_a_time() {
    let ids = (0..=BATCH_MOST).map(|at| json!({"id":format!("m{at}")}));
    let all = (0..BATCH_MOST).map(|at| (at, 204, Value::Null));
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"value":ids.collect::<Vec<_>>()})),
        answers(&all.collect::<Vec<_>>()),
        status(404),
        Reply::json(json!({"value":[]})),
    ])
    .await;
    mail.empty_trash().await.unwrap();
    let requests = mock.finish().await;
    let sent = requests[1].body["requests"].as_array().unwrap();
    assert_eq!(sent.len(), 20);
    assert_eq!(sent[19]["method"], "DELETE");
    assert_eq!(sent[19]["url"], "/me/mailFolders/deleteditems/messages/m19");
    assert_eq!(requests[2].method, "DELETE");
    assert_eq!(
        requests[2].path,
        "/v1.0/me/mailFolders/deleteditems/messages/m20"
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
    let unread = Marks {
        read: Some(false),
        flagged: None,
    };
    let marked = delegated.mark(&[("id".into(), unread)]).await.unwrap();
    only(marked).unwrap();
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

/// A server that can't be reached saw nothing of a request, unlike one that
/// doesn't answer in time.
#[tokio::test]
async fn a_request_that_found_no_server_says_so() {
    let (_dir, mut mock, mail) = mailbox(Vec::new()).await;
    // The mock's port closes with it.
    mock.finish().await;
    let error = mail.folders(None).await.err().unwrap();
    assert!(matches!(error, CoreError::NotConnected(_)), "{error:?}");
    assert_eq!(
        (error.to_string().as_str(), error.code()),
        ("offline", "offline")
    );
}

/// A message on a slow line takes longer than a small request may, and comes
/// for as long as its data does (#1701).
#[tokio::test]
async fn issue_1701_a_graph_message_comes_for_as_long_as_data_does() {
    let raw = "Subject: Plans\r\n\r\nHello.\r\n".repeat(20);
    let text = || Reply::json(json!(raw));
    // Two seconds in all, without a pause near the limit of one.
    let pieces = Pace::Pieces(10, Duration::from_millis(200));
    let (_dir, mut mock, mail) = slow_mailbox(vec![(text(), pieces)]).await;
    let whole = mail.mime("large", MAX_MESSAGE_BYTES).await.unwrap();
    assert_eq!(whole, raw.as_bytes());
    mock.finish().await;

    // One that stops in the middle, or never starts, ends all the same.
    for pace in [Pace::Stops, Pace::After(Duration::from_secs(60))] {
        let (_dir, _mock, mail) = slow_mailbox(vec![(text(), pace)]).await;
        let started = Instant::now();
        let error = mail.mime("large", MAX_MESSAGE_BYTES).await.unwrap_err();
        assert!(matches!(error, CoreError::Offline), "{error:?}");
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(900), "{took:?}");
        assert!(took < Duration::from_secs(20), "{took:?}");
    }

    // One that comes ahead of time holds up the sync, so it ends in time.
    let pieces = Pace::Pieces(10, Duration::from_millis(200));
    let (_dir, _mock, mail) = slow_mailbox(vec![(text(), pieces)]).await;
    let error = mail.mime_ahead("large", MAX_MESSAGE_BYTES).await;
    assert!(matches!(error, Err(CoreError::Offline)), "{error:?}");
}

/// What goes up gets time for its size (#1701).
#[tokio::test]
async fn issue_1701_a_graph_upload_gets_time_for_its_size() {
    let before = || -> crate::smtp::BeforeEnd { Box::pin(async { Ok(()) }) };
    let accepted = || Reply {
        status: 202,
        body: Value::Null,
    };
    let late = || Pace::After(Duration::from_millis(1500));
    // 256 KiB as base64, which is four seconds.
    let large = vec![b'a'; 192 * 1024];
    let (_dir, mut mock, mail) = slow_mailbox(vec![(accepted(), late())]).await;
    mail.send(&large, &before).await.unwrap();
    assert_eq!(mock.finish().await.len(), 1);

    // A small one ends after the second, and may have gone out.
    let (_dir, _mock, mail) = slow_mailbox(vec![(accepted(), late())]).await;
    let sent = mail.send(b"Subject: Plans\r\n\r\n", &before).await;
    assert!(matches!(sent, Err(CoreError::SendUncertain(_))), "{sent:?}");

    // So does a large one once its time is up.
    let never = Pace::After(Duration::from_secs(60));
    let (_dir, _mock, mail) = slow_mailbox(vec![(accepted(), never)]).await;
    let started = Instant::now();
    let sent = mail.send(&large, &before).await;
    assert!(matches!(sent, Err(CoreError::SendUncertain(_))), "{sent:?}");
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(3900), "{took:?}");
    assert!(took < Duration::from_secs(30), "{took:?}");

    // The pieces of a large file have theirs.
    let (_, _, upload) = with_files();
    let session =
        json!({"uploadUrl":"https://outlook.office.com/api/v2.0/session?authtoken=opaque"});
    let (_dir, mut mock, mail) = slow_mailbox(vec![
        (status(201), Pace::AtOnce),
        (created(session), Pace::AtOnce),
        (
            Reply::json(json!({"nextExpectedRanges":["2097152"]})),
            late(),
        ),
        (status(201), late()),
        (accepted(), Pace::AtOnce),
    ])
    .await;
    mail.upload_and_send("draft", &upload, &before)
        .await
        .unwrap();
    assert_eq!(mock.finish().await.len(), 5);
}

/// The user can want a receipt for a draft, so a request for one stays.
#[tokio::test]
async fn a_draft_is_marked_without_a_change_to_its_receipt_request() {
    let (_dir, mut mock, mail) =
        mailbox(vec![Reply::json(json!({"id":"d","changeKey":"two"}))]).await;
    let draft = mail.mark_draft("d", FLAGGED).await.unwrap();
    assert_eq!(draft.change_key.as_deref(), Some("two"));
    let requests = mock.finish().await;
    assert_eq!(requests[0].path, "/v1.0/me/messages/d");
    assert_eq!(
        requests[0].body,
        json!({"isRead":true,"flag":{"flagStatus":"flagged"}})
    );
}

/// What Graph says of the message `id`, unread, when asked whether it asks
/// for a read receipt.
fn receipt(id: &str, asks: bool) -> Value {
    json!({"id":id,"isRead":false,"isReadReceiptRequested":asks})
}

/// The bodies of the changes in a batch.
fn changes(request: &crate::graph::test_server::Request) -> Vec<&Value> {
    let sent = request.body["requests"].as_array().unwrap().iter();
    sent.map(|part| &part["body"]).collect()
}

const FLAGGED: Marks = Marks {
    read: Some(true),
    flagged: Some(true),
};

#[tokio::test]
async fn mark_read_retries_without_read_receipt_field_on_400() {
    let (_dir, mut mock, mail) = mailbox(vec![
        status(400),
        Reply::json(receipt("m1", false)),
        status(200),
    ])
    .await;
    let results = mail.mark(&[("m1".into(), Marks::READ)]).await.unwrap();
    only(results).unwrap();
    let requests = mock.finish().await;
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0].body,
        json!({"isRead": true, "isReadReceiptRequested": false})
    );
    assert_eq!(
        requests[1].path,
        "/v1.0/me/messages/m1?$select=id,isRead,isReadReceiptRequested"
    );
    assert_eq!(requests[2].body, json!({"isRead": true}));
}

#[tokio::test]
async fn a_mailbox_that_refused_the_request_gets_the_next_marks_without_it() {
    let ok = || (200, Value::Null);
    let batch = |of: Vec<(u16, Value)>| {
        let of = of.into_iter().enumerate();
        answers(
            &of.map(|(id, (status, body))| (id, status, body))
                .collect::<Vec<_>>(),
        )
    };
    let (_dir, mut mock, mail) = mailbox(vec![
        status(400),
        Reply::json(receipt("a", false)),
        status(200),
        // The second goes without the request at once.
        Reply::json(receipt("b", false)),
        status(200),
        // Of several, one asks for a receipt. The unread one needs no look.
        status(200),
        batch(vec![
            (200, receipt("c", false)),
            (200, receipt("d", true)),
            (200, receipt("e", false)),
        ]),
        batch(vec![ok(), ok()]),
        status(400),
        status(200),
    ])
    .await;
    for id in ["a", "b"] {
        let marked = mail.mark(&[(id.into(), Marks::READ)]).await.unwrap();
        assert_eq!(only(marked).unwrap(), Marked::Done);
    }
    let unread = Marks {
        read: Some(false),
        flagged: None,
    };
    let marked = mail
        .mark(&[
            ("c".into(), FLAGGED),
            ("d".into(), FLAGGED),
            ("e".into(), Marks::READ),
            ("f".into(), unread),
        ])
        .await
        .unwrap();
    let marked = marked.into_iter().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!(
        marked,
        [Marked::Done, Marked::LeftUnread, Marked::Done, Marked::Done]
    );
    let requests = mock.finish().await;
    let named = |request: &crate::graph::test_server::Request| {
        request.body.to_string().contains("isReadReceiptRequested")
    };
    assert_eq!(
        requests.iter().filter(|it| named(it)).count(),
        3,
        "the first change, the batch that asks, and the one that asks for a receipt"
    );
    assert_eq!(requests[4].body, json!({"isRead":true}));
    assert_eq!(requests[5].body, json!({"isRead":false}));
    assert_eq!(
        changes(&requests[7]),
        [
            &json!({"isRead":true,"flag":{"flagStatus":"flagged"}}),
            &json!({"isRead":true})
        ]
    );
    // The flag goes to the one that stays unread, too.
    assert_eq!(requests[9].path, "/v1.0/me/messages/d");
    assert_eq!(requests[9].body, json!({"flag":{"flagStatus":"flagged"}}));
}

/// Marking it read could send the receipt, so nothing does.
#[tokio::test]
async fn a_message_that_asks_for_a_receipt_stays_unread_where_that_is_kept() {
    let (_dir, mut mock, mail) = mailbox(vec![
        status(400),
        Reply::json(receipt("a", true)),
        status(400),
        // Nothing shows yet that the mailbox refuses this for every message.
        status(400),
        Reply::json(receipt("b", true)),
        status(400),
        status(200),
    ])
    .await;
    let marked = mail.mark(&[("a".into(), Marks::READ)]).await.unwrap();
    assert_eq!(only(marked).unwrap(), Marked::LeftUnread);
    let marked = mail.mark(&[("b".into(), FLAGGED)]).await.unwrap();
    assert_eq!(only(marked).unwrap(), Marked::LeftUnread);
    let requests = mock.finish().await;
    let sent = requests.iter().filter(|request| request.method == "PATCH");
    let read = json!({"isRead":true,"isReadReceiptRequested":false});
    let both = json!({
        "isRead":true,"isReadReceiptRequested":false,"flag":{"flagStatus":"flagged"}
    });
    let dropped = json!({"isReadReceiptRequested":false});
    let flag = json!({"flag":{"flagStatus":"flagged"}});
    assert_eq!(
        sent.map(|request| &request.body).collect::<Vec<_>>(),
        [&read, &dropped, &both, &dropped, &flag]
    );
}

#[tokio::test]
async fn a_message_may_ask_for_a_receipt_when_graph_does_not_say() {
    let unknown = json!({"id":"a","isRead":false,"isReadReceiptRequested":null});
    let (_dir, mut mock, mail) =
        mailbox(vec![status(400), Reply::json(unknown), status(400)]).await;
    let marked = mail.mark(&[("a".into(), Marks::READ)]).await.unwrap();
    assert_eq!(only(marked).unwrap(), Marked::LeftUnread);
    mock.finish().await;
}

#[tokio::test]
async fn a_message_is_marked_once_its_receipt_request_or_its_unread_state_is_gone() {
    let mut read = receipt("b", true);
    read["isRead"] = json!(true);
    let (_dir, mut mock, mail) = mailbox(vec![
        status(400),
        Reply::json(receipt("a", true)),
        // The server drops the request, so the first refusal was over
        // something else.
        status(200),
        status(200),
        // Another device has read this one.
        status(400),
        Reply::json(read),
        status(200),
    ])
    .await;
    for id in ["a", "b"] {
        let marked = mail.mark(&[(id.into(), Marks::READ)]).await.unwrap();
        assert_eq!(only(marked).unwrap(), Marked::Done);
    }
    let requests = mock.finish().await;
    assert_eq!(requests[2].body, json!({"isReadReceiptRequested":false}));
    assert_eq!(requests[3].body, json!({"isRead":true}));
    assert_eq!(requests[6].body, json!({"isRead":true}));
}

/// One message proves nothing about the next, as on a work account.
#[tokio::test]
async fn a_receipt_request_is_taken_back_even_after_another_message_kept_its_own() {
    let (_dir, mut mock, mail) = mailbox(vec![
        status(400),
        Reply::json(receipt("odd", false)),
        status(200),
        Reply::json(receipt("a", true)),
        status(200),
        status(200),
        status(200),
    ])
    .await;
    for id in ["odd", "a"] {
        let marked = mail.mark(&[(id.into(), Marks::READ)]).await.unwrap();
        assert_eq!(only(marked).unwrap(), Marked::Done);
    }
    mail.decline_receipt("b").await.unwrap();
    let requests = mock.finish().await;
    let dropped = json!({"isReadReceiptRequested":false});
    assert_eq!(requests[4].body, dropped);
    assert_eq!(requests[5].body, json!({"isRead":true}));
    assert_eq!(requests[6].path, "/v1.0/me/messages/b");
    assert_eq!(requests[6].body, dropped);
}

#[tokio::test]
async fn a_refusal_for_another_reason_stays_one_and_changes_nothing_for_the_next() {
    let (_dir, mut mock, mail) = mailbox(vec![
        status(400),
        Reply::json(receipt("a", false)),
        status(400),
        status(400),
        status(400),
        status(200),
        status(403),
    ])
    .await;
    // Refused without the request too, or already when asked for it.
    for _ in 0..2 {
        let marked = mail.mark(&[("a".into(), Marks::READ)]).await.unwrap();
        assert!(matches!(only(marked), Err(CoreError::ExchangeRefused(_))));
    }
    let marked = mail.mark(&[("a".into(), Marks::READ)]).await.unwrap();
    assert_eq!(only(marked).unwrap(), Marked::Done);
    let marked = mail.mark(&[("a".into(), Marks::READ)]).await.unwrap();
    assert!(matches!(only(marked), Err(CoreError::ExchangeRefused(_))));
    let requests = mock.finish().await;
    let both = json!({"isRead":true,"isReadReceiptRequested":false});
    assert_eq!(requests[5].body, both);
}

#[tokio::test]
async fn mail_left_unread_does_not_hold_up_the_rest_of_its_folder() {
    let page = |ids: std::ops::Range<usize>| {
        let ids = ids.map(|id| json!({"id":format!("m{id}")}));
        Reply::json(json!({"value": ids.collect::<Vec<_>>()}))
    };
    let each = |ids: std::ops::Range<usize>, status: u16, body: &dyn Fn(usize) -> Value| {
        let ids = ids.enumerate();
        answers(
            &ids.map(|(at, id)| (at, status, body(id)))
                .collect::<Vec<_>>(),
        )
    };
    let asks = |ids| each(ids, 200, &|id| receipt(&format!("m{id}"), id < 60));
    let refused = |ids| each(ids, 400, &|_| Value::Null);
    // 60 ask for a receipt, and one behind them doesn't.
    let mut replies = vec![page(0..50)];
    for part in [0..20, 20..40, 40..50] {
        replies.extend([refused(part.clone()), asks(part.clone()), refused(part)]);
    }
    replies.extend([page(0..50), page(50..61)]);
    replies.extend([refused(50..61), asks(50..61), status(200), refused(50..60)]);
    replies.extend([page(0..50), page(50..60), page(0..0)]);
    let (_dir, mut mock, mail) = mailbox(replies).await;
    let mut left = Vec::new();
    let marked = mail.mark_folder_read("inbox", 1000, &mut left).await;
    marked.unwrap();
    assert_eq!(left, (0..60).map(|id| format!("m{id}")).collect::<Vec<_>>());
    let requests = mock.finish().await;
    let lists = requests
        .iter()
        .filter(|it| it.path.contains("$filter") || it.path.contains("%24filter"));
    let skipped = lists.map(|it| {
        let (_, skip) = it.path.split_once("skip=")?;
        Some(skip.to_owned())
    });
    let skip = |n: &str| Some(n.to_owned());
    assert_eq!(
        skipped.collect::<Vec<_>>(),
        [None, None, skip("50"), None, skip("50"), skip("60")]
    );
    let marked = requests.iter().rfind(|it| it.method == "PATCH").unwrap();
    assert_eq!(marked.path, "/v1.0/me/mailFolders/inbox/messages/m60");
    assert_eq!(marked.body, json!({"isRead":true}));
}

#[tokio::test]
async fn marking_a_folder_read_names_what_it_left_even_if_it_breaks_off() {
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"value":[{"id":"a"},{"id":"b"}]})),
        answers(&[(0, 403, Value::Null), (1, 400, Value::Null)]),
        Reply::json(receipt("b", true)),
        status(400),
    ])
    .await;
    let mut left = Vec::new();
    let marked = mail.mark_folder_read("inbox", 1000, &mut left).await;
    assert!(matches!(marked, Err(CoreError::ExchangeRefused(_))));
    assert_eq!(left, ["b"]);
    mock.finish().await;
}

#[tokio::test]
async fn a_folder_that_is_not_marked_ends_the_try() {
    let list = || Reply::json(json!({"value":[{"id":"a"}]}));
    let (_dir, mut mock, mail) = mailbox(vec![list(), status(200), list()]).await;
    assert!(
        mail.mark_folder_read("inbox", 1000, &mut Vec::new())
            .await
            .is_err()
    );
    mock.finish().await;
}

#[tokio::test]
async fn declining_a_receipt_ends_well_where_the_request_is_kept() {
    let (_dir, mut mock, mail) = mailbox(vec![status(400), status(403), status(404)]).await;
    mail.decline_receipt("a").await.unwrap();
    assert!(matches!(
        mail.decline_receipt("a").await,
        Err(CoreError::ExchangeRefused(_))
    ));
    assert!(matches!(
        mail.decline_receipt("a").await,
        Err(CoreError::NotFound(_))
    ));
    let requests = mock.finish().await;
    assert_eq!(requests[0].body, json!({"isReadReceiptRequested":false}));
}

#[tokio::test]
async fn a_search_escapes_its_text_and_stays_in_its_mailbox_and_folder() {
    let next = "https://graph.microsoft.com/v1.0/me/mailFolders('a%2Fb')/messages?$skiptoken=2";
    let (_dir, mut mock, mail) = mailbox(vec![
        Reply::json(json!({"value":[], "@odata.nextLink":next})),
        Reply::json(json!({"value":[], "@odata.nextLink":next})),
        Reply::json(json!({"value":[], "@odata.nextLink":"https://example.com/v1.0/me/messages"})),
    ])
    .await;
    let query = Query::Search(r#"subject:"a+b & c#\ é" AND from:ana*"#);
    let found = mail.search(Some("a/b"), query, 25, None).await.unwrap();
    assert_eq!(found.next.as_deref(), Some(next));
    // The same page again would never end.
    assert!(
        mail.search(Some("a/b"), query, 25, Some(next))
            .await
            .is_err()
    );
    assert!(mail.search(None, query, 25, None).await.is_err());
    // What a cursor names is checked before anything is asked.
    for other in [
        next,
        "https://graph.microsoft.com/v1.0/me/mailFolders/a/messages",
        "https://graph.microsoft.com/v1.0/me/messages/delta",
        "https://graph.microsoft.com/v1.0/me/contacts",
        "https://graph.microsoft.com/v1.0/users",
        "https://example.com/v1.0/me/messages",
    ] {
        assert!(
            mail.search(None, query, 25, Some(other)).await.is_err(),
            "{other}"
        );
    }
    let requests = mock.finish().await;
    let (path, sent) = requests[0].path.split_once('?').unwrap();
    assert_eq!(path, "/v1.0/me/mailFolders/a%2Fb/messages");
    assert!(sent.ends_with(
        "&%24top=25&%24search=%22subject%3A%5C%22a%2Bb%20%26%20c%23%5C%5C%20%C3%A9%5C%22%20AND%20from%3Aana*%22"
    ), "{sent}");
}

#[tokio::test]
async fn a_shared_mailbox_is_searched_with_the_delegates_grant() {
    let (_dir, _personal, mail) = mailbox(Vec::new()).await;
    let mut shared = MockGraph::start(vec![
        Reply::json(json!({"value":[]})),
        Reply::json(json!({"value":[]})),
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
    let query = Query::Search("plan*");
    for other in [
        "https://graph.microsoft.com/v1.0/me/messages?$skiptoken=2",
        "https://graph.microsoft.com/v1.0/users/other@example.com/messages?$skiptoken=2",
    ] {
        assert!(
            delegated
                .search(None, query, 25, Some(other))
                .await
                .is_err()
        );
    }
    delegated.search(None, query, 25, None).await.unwrap();
    let query = Query::Filter("receivedDateTime ge 1900-01-01T00:00:00Z");
    delegated.search(None, query, 25, None).await.unwrap();
    let requests = shared.finish().await;
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(
            request
                .path
                .starts_with("/v1.0/users/team@example.com/messages?"),
            "{}",
            request.path
        );
    }
    assert!(requests[0].path.ends_with("&%24search=%22plan*%22"));
}
