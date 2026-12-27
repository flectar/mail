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
        [Ok(()), Err(CoreError::NotFound(_)), Ok(())]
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
        [Err(CoreError::Exchange(_)), Ok(())]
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
        [Err(CoreError::Exchange(_)), Ok(())]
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
