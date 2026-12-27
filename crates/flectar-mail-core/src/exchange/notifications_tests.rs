//! Streaming notifications: the messages of a streamed answer as the
//! network cuts them, what their events tell, and a subscription's life
//! against the fake mailbox. The answers follow the examples of Microsoft's
//! EWS reference and how-to pages.

use super::*;
use crate::error::LimitKind;
use crate::exchange::test_mailbox::{AFFINITY_COOKIE, Item as Mail, Mailbox, ago};
use crate::exchange::test_server::{CERT, FakeExchange, Setup};
use crate::exchange::{Credentials, Endpoint};
use crate::net::proxy::Owner;

/// How long a test waits for what a server should have sent.
const PATIENCE: Duration = Duration::from_secs(10);

/// A message of a stream of events holding `messages`, in an envelope as
/// Exchange writes them.
fn streamed(messages: &str) -> String {
    format!(
        concat!(
            r#"<Envelope xmlns="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<soap11:Header xmlns:soap11="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<ServerVersionInfo xmlns="http://schemas.microsoft.com/exchange/services/2006/types" MajorVersion="15" MinorVersion="2" MajorBuildNumber="1748" MinorBuildNumber="10"/>"#,
            "</soap11:Header>",
            r#"<soap11:Body xmlns:soap11="http://schemas.xmlsoap.org/soap/envelope/">"#,
            r#"<m:GetStreamingEventsResponse xmlns:m="http://schemas.microsoft.com/exchange/services/2006/messages" xmlns:t="http://schemas.microsoft.com/exchange/services/2006/types">"#,
            "<m:ResponseMessages>{messages}</m:ResponseMessages>",
            "</m:GetStreamingEventsResponse></soap11:Body></Envelope>",
        ),
        messages = messages,
    )
}

/// A successful response message holding `content`.
fn success(content: &str) -> String {
    format!(
        concat!(
            r#"<m:GetStreamingEventsResponseMessage ResponseClass="Success">"#,
            "<m:ResponseCode>NoError</m:ResponseCode>{content}",
            "</m:GetStreamingEventsResponseMessage>",
        ),
        content = content,
    )
}

/// A response message with a notification holding `events`.
fn events(events: &str) -> String {
    success(&format!(
        concat!(
            "<m:Notifications><m:Notification>",
            "<t:SubscriptionId>f6bc657d-dde1-4f94-952d-143b95d6483d</t:SubscriptionId>",
            "{events}</m:Notification></m:Notifications>",
        ),
        events = events,
    ))
}

/// A response message reporting `code`, as the reference's error example.
fn error(code: &str) -> String {
    format!(
        concat!(
            r#"<m:GetStreamingEventsResponseMessage ResponseClass="Error">"#,
            "<m:MessageText></m:MessageText><m:DescriptiveLinkKey>0</m:DescriptiveLinkKey>",
            "<m:ResponseCode>{code}</m:ResponseCode><m:ConnectionStatus>Closed</m:ConnectionStatus>",
            "</m:GetStreamingEventsResponseMessage>",
        ),
        code = code,
    )
}

/// The events of a new message in the inbox, from the example of "Stream
/// notifications about mailbox events by using EWS in Exchange": the item
/// made, new mail, and the inbox's unread count.
const NEW_MAIL: &str = concat!(
    "<t:CreatedEvent><t:TimeStamp>2013-09-16T04:31:29Z</t:TimeStamp>",
    r#"<t:ItemId Id="AAMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwBGAAAAAABSSWVKrmGUTJE+MVIvofglBwDZGACZQpSgSpyNkexYe2b7AAAAAAENAADZGACZQpSgSpyNkexYe2b7AAANGFYwAAA=" ChangeKey="CQAAAA==" />"#,
    r#"<t:ParentFolderId Id="AQMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwAuAAADUkllSq5hlEyRPjFSL6H4JQEA2RgAmUKUoEqcjZHsWHtm+wAAAgENAAAA" ChangeKey="AQAAAA==" />"#,
    "</t:CreatedEvent>",
    "<t:NewMailEvent><t:TimeStamp>2013-09-16T04:31:29Z</t:TimeStamp>",
    r#"<t:ItemId Id="AAMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwBGAAAAAABSSWVKrmGUTJE+MVIvofglBwDZGACZQpSgSpyNkexYe2b7AAAAAAENAADZGACZQpSgSpyNkexYe2b7AAANGFYwAAA=" ChangeKey="CQAAAA==" />"#,
    r#"<t:ParentFolderId Id="AQMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwAuAAADUkllSq5hlEyRPjFSL6H4JQEA2RgAmUKUoEqcjZHsWHtm+wAAAgENAAAA" ChangeKey="AQAAAA==" />"#,
    "</t:NewMailEvent>",
    "<t:ModifiedEvent><t:TimeStamp>2013-09-16T04:31:29Z</t:TimeStamp>",
    r#"<t:FolderId Id="AQMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwAuAAADUkllSq5hlEyRPjFSL6H4JQEA2RgAmUKUoEqcjZHsWHtm+wAAAgENAAAA" ChangeKey="AQAAAA==" />"#,
    r#"<t:ParentFolderId Id="AQMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwAuAAADUkllSq5hlEyRPjFSL6H4JQEA2RgAmUKUoEqcjZHsWHtm+wAAAgEJAAAA" ChangeKey="AQAAAA==" />"#,
    "<t:UnreadCount>1</t:UnreadCount></t:ModifiedEvent>",
);

const INBOX_ID: &str = "AQMkADkzNjJjODUzLWZhMDMtNDVkMS05ZDdjLWVmMDlkYjQ1Zjc4MwAuAAADUkllSq5hlEyRPjFSL6H4JQEA2RgAmUKUoEqcjZHsWHtm+wAAAgENAAAA";

/// What a message of a stream of events tells.
fn notice_of(message: &str) -> Notice {
    notice(&xml::parse(message).unwrap()).unwrap()
}

fn folders(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

/// The messages of `stream` when it comes in parts of `size` bytes.
fn split(stream: &[u8], size: usize) -> Vec<String> {
    let mut messages = Messages::default();
    let mut found = Vec::new();
    for part in stream.chunks(size) {
        messages.push(part);
        while let Some(message) = messages.next().unwrap() {
            found.push(message);
        }
    }
    found
}

#[test]
fn finds_each_message_wherever_the_network_cuts_the_stream() {
    let first = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>{}"#,
        streamed(&success("<m:ConnectionStatus>OK</m:ConnectionStatus>"))
    );
    let second = streamed(&events(NEW_MAIL));
    let third = streamed(&success("<m:ConnectionStatus>Closed</m:ConnectionStatus>"));
    let stream = format!("\u{feff}{first}\r\n{second}{third}\r\n");
    for size in [1, 2, 3, 7, 64, 1000, stream.len()] {
        assert_eq!(
            split(stream.as_bytes(), size),
            vec![first.clone(), second.clone(), third.clone()],
            "in parts of {size}"
        );
    }
    // Each is a whole envelope.
    assert_eq!(notice_of(&second).changes.folders, folders(&[INBOX_ID]),);
}

#[test]
fn follows_markup_that_looks_like_an_end() {
    // A prefixed root, a `>` and `/>` in attribute values, an end tag of
    // the root's name in a comment and in CDATA, an instruction and an
    // empty element.
    let message = concat!(
        r#"<s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" a='x>y' b="/>">"#,
        "<!-- </s:Envelope> -- -->",
        "<?note </s:Envelope> ?>",
        "<s:Body><x><![CDATA[</s:Envelope> ]] ]]]></x><y/></s:Body>",
        "</s:Envelope >",
    );
    let empty = r#"<Envelope xmlns="http://schemas.xmlsoap.org/soap/envelope/"/>"#;
    let stream = format!("{message}{empty}");
    for size in [1, 5, stream.len()] {
        assert_eq!(
            split(stream.as_bytes(), size),
            vec![message.to_owned(), empty.to_owned()],
        );
    }
}

#[test]
fn turns_down_a_stream_that_holds_no_messages() {
    for (stream, why) in [
        (
            "<Envelope/>junk",
            "holds something other than XML between its messages",
        ),
        ("</Envelope>", "holds an end tag without its start"),
        ("< Envelope/>", "holds a tag without a name"),
        (
            "<!DOCTYPE Envelope>",
            "holds a declaration SOAP doesn't allow",
        ),
    ] {
        let mut messages = Messages::default();
        messages.push(stream.as_bytes());
        let mut result = messages.next();
        while let Ok(Some(_)) = result {
            result = messages.next();
        }
        assert_eq!(result, Err(why), "{stream}");
    }
    // A message that never ends, as far as the limit.
    let mut messages = Messages::default();
    messages.push(b"<Envelope><Body>");
    messages.push(&vec![b'x'; MESSAGE_LIMIT]);
    assert_eq!(messages.next(), Err("holds a message larger than 1 MiB"));
    // Bytes that aren't UTF-8.
    let mut messages = Messages::default();
    messages.push(b"<Envelope>\xff</Envelope>");
    assert_eq!(messages.next(), Err("isn't UTF-8"));
}

#[test]
fn events_tell_which_folders_changed() {
    // The inbox's mail changed, and the inbox's counts: the folder's own
    // event has the folder tree synced too.
    let notice = notice_of(&streamed(&events(NEW_MAIL)));
    assert_eq!(notice.changes.folders, folders(&[INBOX_ID]));
    assert!(notice.changes.tree);
    assert!(!notice.closed);
    assert_eq!(notice.trouble, None);

    // A move names both folders, and a copy too.
    for kind in ["MovedEvent", "CopiedEvent"] {
        let moved = format!(
            concat!(
                "<t:{kind}><t:TimeStamp>2026-12-19T09:00:00Z</t:TimeStamp>",
                r#"<t:ItemId Id="new" ChangeKey="c"/><t:ParentFolderId Id="archive" ChangeKey="c"/>"#,
                r#"<t:OldItemId Id="old" ChangeKey="c"/><t:OldParentFolderId Id="inbox" ChangeKey="c"/>"#,
                "</t:{kind}>",
            ),
            kind = kind
        );
        let notice = notice_of(&streamed(&events(&moved)));
        assert_eq!(notice.changes.folders, folders(&["archive", "inbox"]));
        assert!(!notice.changes.tree);
    }

    // A folder made under the root has the tree synced, and the folder's
    // mail.
    let created = concat!(
        "<t:CreatedEvent><t:TimeStamp>2026-12-19T09:00:00Z</t:TimeStamp>",
        r#"<t:FolderId Id="projects" ChangeKey="c"/><t:ParentFolderId Id="root" ChangeKey="c"/>"#,
        "</t:CreatedEvent>",
    );
    let notice = notice_of(&streamed(&events(created)));
    assert_eq!(notice.changes.folders, folders(&["projects"]));
    assert!(notice.changes.tree);
}

#[test]
fn status_events_change_nothing() {
    let status = "<t:StatusEvent><t:Watermark>AQAAAA==</t:Watermark></t:StatusEvent>";
    let notice = notice_of(&streamed(&events(status)));
    assert!(notice.changes.is_empty());
    assert_eq!(notice, Notice::default());
    // Nor does the message that opens a connection.
    let open = notice_of(&streamed(&success(
        "<m:ConnectionStatus>OK</m:ConnectionStatus>",
    )));
    assert_eq!(open, Notice::default());
    // The one that closes it says so.
    let closed = notice_of(&streamed(&success(
        "<m:ConnectionStatus>Closed</m:ConnectionStatus>",
    )));
    assert!(closed.closed);
}

#[test]
fn errors_say_what_became_of_the_subscription() {
    for code in [
        "ErrorSubscriptionNotFound",
        "ErrorInvalidSubscription",
        "ErrorExpiredSubscription",
        "ErrorReadEventsFailed",
        "ErrorEventNotFound",
        "ErrorSubscriptionUnsubscribed",
        "ErrorProxyRequestNotAllowed",
        "ErrorProxiedSubscriptionCallFailure",
        "ErrorSubscriptionAccessDenied",
    ] {
        let notice = notice_of(&streamed(&error(code)));
        assert_eq!(notice.trouble, Some(Trouble::Lost(code.to_owned())));
        assert!(notice.closed);
    }
    let missed = notice_of(&streamed(&error("ErrorMissedNotificationEvents")));
    assert_eq!(missed.trouble, Some(Trouble::Missed));
    let replaced = notice_of(&streamed(&error("ErrorNewEventStreamConnectionOpened")));
    assert_eq!(replaced.trouble, Some(Trouble::Replaced));
    let busy = notice_of(&streamed(&error("ErrorServerBusy")));
    match busy.trouble {
        Some(Trouble::Failed(problem)) => match problem.into_error("mail.example.com") {
            CoreError::RateLimited { kind, .. } => assert_eq!(kind, LimitKind::Requests),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

async fn start(mailbox: &Mailbox) -> (FakeExchange, Client) {
    let server = FakeExchange::start(Setup {
        answer: mailbox.answer(),
        ..Setup::ntlm()
    })
    .await;
    let client = Client::new(
        &Endpoint {
            url: server.url(),
            trusted_certificate_pem: CERT.into(),
            owner: Owner::App,
        },
        Credentials {
            user: "EXAMPLE\\ana".into(),
            password: "s3cret".into(),
        },
    )
    .unwrap()
    .with_affinity("ana@example.com")
    .unwrap();
    (server, client)
}

/// The next notice of `events` that tells something.
async fn telling(events: &mut Events) -> Notice {
    loop {
        let notice = events.next(PATIENCE).await.unwrap().expect("a notice");
        if notice != Notice::default() {
            return notice;
        }
    }
}

#[tokio::test]
async fn subscribes_to_every_folder_on_the_mailbox_server() {
    let mailbox = Mailbox::new();
    let (server, client) = start(&mailbox).await;
    let id = client.subscribe().await.unwrap();
    assert_eq!(mailbox.subscriptions(), vec![id.clone()]);
    let subscribe = &mailbox.requests("Subscribe")[0];
    assert!(
        subscribe.contains(r#"<m:StreamingSubscriptionRequest SubscribeToAllFolders="true">"#),
        "{subscribe}"
    );
    for kind in EVENT_TYPES {
        assert!(subscribe.contains(&format!("<t:EventType>{kind}</t:EventType>")));
    }
    assert!(!subscribe.contains("FolderIds"));
    // Each request names the mailbox, and prefers the server it's on.
    let seen = server.seen();
    assert!(seen.iter().all(|seen| {
        seen.anchor_mailbox.as_deref() == Some("ana@example.com")
            && seen.prefer_affinity.as_deref() == Some("true")
    }));
    assert!(seen.iter().all(|seen| seen.cookie.is_none()));

    // The requests that follow go to the server the subscription is on.
    let mut events = client.events(&id, 30).await.unwrap();
    let cookie = format!("{AFFINITY_COOKIE}=mbx1.example.com~1942062522");
    let last = server.seen().last().cloned().unwrap();
    assert!(
        last.body.contains("<m:GetStreamingEvents>"),
        "{}",
        last.body
    );
    assert!(last.body.contains(&format!(
        "<m:SubscriptionIds><t:SubscriptionId>{id}</t:SubscriptionId></m:SubscriptionIds>"
    )));
    assert!(
        last.body
            .contains("<m:ConnectionTimeout>30</m:ConnectionTimeout>")
    );
    assert_eq!(last.cookie.as_deref(), Some(cookie.as_str()));
    assert_eq!(
        events.next(PATIENCE).await.unwrap(),
        Some(Notice::default())
    );

    // A new subscription goes to the server that has the mailbox now.
    let renewed = client.subscribe().await.unwrap();
    assert_ne!(renewed, id);
    let subscribing = server
        .seen()
        .into_iter()
        .filter(|seen| seen.body.contains("<m:Subscribe>"))
        .collect::<Vec<_>>();
    assert_eq!(subscribing.len(), 2);
    assert_eq!(subscribing[1].cookie, None);
    client.unsubscribe(&id).await.unwrap();
    let last = server.seen().last().cloned().unwrap();
    assert_eq!(
        last.cookie,
        Some(format!("{AFFINITY_COOKIE}=mbx2.example.com~1942062522"))
    );
}

#[tokio::test]
async fn events_come_as_the_mailbox_changes() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let id = client.subscribe().await.unwrap();
    // Events wait for the connection.
    mailbox.add_item(Mail::message("i-1", "f-inbox", "Hello", &ago(0)));
    let mut events = client.events(&id, 30).await.unwrap();
    let notice = telling(&mut events).await;
    assert_eq!(notice.changes.folders, folders(&["f-inbox"]));
    assert!(notice.changes.tree);

    // And come as they happen.
    mailbox.move_item("i-1", "f-junk", "i-2");
    let notice = telling(&mut events).await;
    assert_eq!(notice.changes.folders, folders(&["f-inbox", "f-junk"]));

    // Status events while nothing happens, then the end of the connection.
    mailbox.heartbeat();
    assert_eq!(
        events.next(PATIENCE).await.unwrap(),
        Some(Notice::default())
    );
    mailbox.close_streams();
    let closed = events.next(PATIENCE).await.unwrap().unwrap();
    assert!(closed.closed);
    assert_eq!(events.next(PATIENCE).await.unwrap(), None);
}

#[tokio::test]
async fn a_lost_subscription_says_so() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let mut events = client.events("sub-404", 30).await.unwrap();
    let notice = events.next(PATIENCE).await.unwrap().unwrap();
    assert_eq!(
        notice.trouble,
        Some(Trouble::Lost("ErrorSubscriptionNotFound".into()))
    );
    assert!(notice.closed);
    assert_eq!(events.next(PATIENCE).await.unwrap(), None);
}

#[tokio::test]
async fn a_second_connection_takes_over_the_events() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let id = client.subscribe().await.unwrap();
    let mut first = client.events(&id, 30).await.unwrap();
    assert_eq!(first.next(PATIENCE).await.unwrap(), Some(Notice::default()));
    let mut second = client.events(&id, 30).await.unwrap();
    let notice = first.next(PATIENCE).await.unwrap().unwrap();
    assert_eq!(notice.trouble, Some(Trouble::Replaced));
    assert_eq!(
        second.next(PATIENCE).await.unwrap(),
        Some(Notice::default())
    );
}

#[tokio::test]
async fn a_server_that_says_nothing_counts_as_gone() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let id = client.subscribe().await.unwrap();
    let mut events = client.events(&id, 30).await.unwrap();
    assert_eq!(
        events.next(PATIENCE).await.unwrap(),
        Some(Notice::default())
    );
    let quiet = Duration::from_millis(200);
    match events.next(quiet).await {
        Err(CoreError::Network(message)) => assert!(message.contains("sent nothing"), "{message}"),
        other => panic!("{other:?}"),
    }
    // A connection that breaks off fails too.
    let mut events = client.events(&id, 30).await.unwrap();
    assert_eq!(
        events.next(PATIENCE).await.unwrap(),
        Some(Notice::default())
    );
    mailbox.hang_up_streams();
    match events.next(PATIENCE).await {
        Err(CoreError::Network(message)) => assert!(message.contains("broke off"), "{message}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn unsubscribing_ends_the_events() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let id = client.subscribe().await.unwrap();
    let mut events = client.events(&id, 30).await.unwrap();
    assert_eq!(
        events.next(PATIENCE).await.unwrap(),
        Some(Notice::default())
    );
    client.unsubscribe(&id).await.unwrap();
    assert!(mailbox.subscriptions().is_empty());
    assert_eq!(events.next(PATIENCE).await.unwrap(), None);
    // A subscription that's gone can't end again.
    let error = client.unsubscribe(&id).await.unwrap_err();
    assert!(
        error.to_string().contains("ErrorSubscriptionNotFound"),
        "{error}"
    );
}

#[tokio::test]
async fn a_subscription_turned_down_says_why() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    mailbox.refuse("Subscribe", "ErrorServerBusy");
    match client.subscribe().await {
        Err(CoreError::RateLimited { kind, .. }) => assert_eq!(kind, LimitKind::Requests),
        other => panic!("{other:?}"),
    }
    mailbox.refuse("Subscribe", "ErrorExceededSubscriptionCount");
    let error = client.subscribe().await.unwrap_err();
    assert!(
        error.to_string().contains("ErrorExceededSubscriptionCount"),
        "{error}"
    );
    assert!(mailbox.subscriptions().is_empty());
}
