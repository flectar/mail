//! The changes the client makes, against the fake mailbox: the requests
//! they send, as the EWS reference describes them, and what answers that
//! turn them down tell the app.

use super::*;
use crate::exchange::test_mailbox::{Item as Mail, Mailbox, NOTIFY_READ, ROOT, ago};
use crate::exchange::test_server::{CERT, FakeExchange, Setup};
use crate::exchange::{Credentials, Endpoint};
use crate::net::proxy::Owner;
use std::sync::atomic::{AtomicUsize, Ordering};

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
    .unwrap();
    (server, client)
}

fn ids(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn marked(ids: &[&str], marks: Marks) -> Vec<(String, Marks)> {
    ids.iter().map(|id| ((*id).to_owned(), marks)).collect()
}

fn with_flag(flagged: bool) -> Marks {
    Marks {
        flagged: Some(flagged),
        ..Marks::default()
    }
}

/// A message whose sender asked for a read receipt.
fn asking(id: &str, subject: &str) -> Mail {
    Mail {
        message_flags: Some(NOTIFY_READ),
        ..Mail::message(id, "f-inbox", subject, &ago(1))
    }
}

#[tokio::test]
async fn marking_read_or_deleting_never_has_the_server_send_a_receipt() {
    let mailbox = Mailbox::new();
    mailbox.add_item(asking("m-1", "Plan"));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "Notes", &ago(1)));
    mailbox.add_item(asking("m-3", "Offer"));
    let (_server, client) = start(&mailbox).await;

    let outcomes = client
        .mark_items(&marked(&["m-1", "m-2", "gone"], Marks::READ))
        .await
        .unwrap();
    assert!(outcomes[0].is_ok() && outcomes[1].is_ok(), "{outcomes:?}");
    assert_eq!(
        outcomes[2].as_ref().unwrap_err().code(),
        "ErrorItemNotFound"
    );
    let plan = mailbox.item("m-1").unwrap();
    assert!(plan.is_read && mailbox.item("m-2").unwrap().is_read);
    // The receipt waits for the user's answer.
    assert!(plan.receipt_pending());
    let [update] = <[String; 1]>::try_from(mailbox.requests("UpdateItem")).unwrap();
    assert!(
        update.contains(r#"SuppressReadReceipts="true""#),
        "{update}"
    );
    assert!(update.contains(r#"ConflictResolution="AlwaysOverwrite""#));

    // Unread mail deleted for good goes to Recoverable Items, without the
    // notice that it was deleted unread.
    let outcomes = client.delete_items(&ids(&["m-3"])).await.unwrap();
    assert!(outcomes[0].is_ok(), "{outcomes:?}");
    assert_eq!(
        mailbox.deletions(),
        vec![("m-3".to_owned(), "SoftDelete".to_owned())]
    );
    assert!(mailbox.receipts_sent().is_empty());
}

#[tokio::test]
async fn one_request_marks_each_message_in_its_own_way() {
    let mailbox = Mailbox::new();
    for id in ["m-1", "m-2", "m-3"] {
        mailbox.add_item(Mail::message(id, "f-inbox", "Plan", &ago(1)));
    }
    let (_server, client) = start(&mailbox).await;
    let both = Marks {
        read: Some(true),
        flagged: Some(true),
    };
    let marks = [
        ("m-1", both),
        ("m-2", with_flag(true)),
        ("m-3", Marks::READ),
    ];
    let marks = marks.map(|(id, marks)| (id.to_owned(), marks));
    let outcomes = client.mark_items(&marks).await.unwrap();
    assert!(outcomes.iter().all(|it| it.is_ok()), "{outcomes:?}");
    let now = ["m-1", "m-2", "m-3"].map(|id| {
        let item = mailbox.item(id).unwrap();
        (item.is_read, item.flagged)
    });
    assert_eq!(now, [(true, true), (false, true), (true, false)]);
    assert_eq!(mailbox.operations(), ["UpdateItem"]);
}

#[tokio::test]
async fn an_update_that_needs_the_change_key_reads_it_and_goes_again() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    mailbox.change_item("m-1", |_| {});
    mailbox.require_change_keys();
    let (_server, client) = start(&mailbox).await;

    let outcomes = client
        .mark_items(&marked(&["m-1"], with_flag(true)))
        .await
        .unwrap();
    assert!(outcomes[0].is_ok(), "{outcomes:?}");
    assert_eq!(
        mailbox.operations(),
        ["UpdateItem", "GetItem", "UpdateItem"]
    );
    let updates = mailbox.requests("UpdateItem");
    assert!(!updates[0].contains("ChangeKey"), "{}", updates[0]);
    assert!(updates[1].contains(r#"<t:ItemId Id="m-1" ChangeKey="k2"/>"#));
    // The flag is set as its status property too.
    let flagged = mailbox.item("m-1").unwrap();
    assert!(flagged.flagged);
    assert_eq!(flagged.flag_status.as_deref(), Some("2"));

    // Clearing it deletes the property, which a message that isn't flagged
    // doesn't have.
    let outcomes = client
        .mark_items(&marked(&["m-1"], with_flag(false)))
        .await
        .unwrap();
    assert!(outcomes[0].is_ok(), "{outcomes:?}");
    let cleared = mailbox.item("m-1").unwrap();
    assert!(!cleared.flagged);
    assert_eq!(cleared.flag_status, None);
    assert!(
        mailbox.requests("UpdateItem")[3]
            .contains(r#"<t:DeleteItemField><t:ExtendedFieldURI PropertyTag="0x1090""#)
    );
}

#[tokio::test]
async fn a_move_gives_the_id_the_message_has_in_its_new_folder() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    let (_server, client) = start(&mailbox).await;

    let moved = client
        .move_items(
            &ids(&["m-1", "gone"]),
            FolderRef::Distinguished("deleteditems"),
        )
        .await
        .unwrap();
    let ItemRef { id, change_key } = moved[0].as_ref().unwrap().clone().unwrap();
    assert_eq!(change_key.as_deref(), Some("k2"));
    let new_id = id;
    assert_eq!(mailbox.item(&new_id).unwrap().folder, "f-deleted");
    assert!(mailbox.item("m-1").is_none());
    assert_eq!(moved[1].as_ref().unwrap_err().code(), "ErrorItemNotFound");
    assert!(
        mailbox.requests("MoveItem")[0].contains("<m:ReturnNewItemIds>true</m:ReturnNewItemIds>")
    );

    let problem = client
        .move_items(&ids(&[new_id.as_str()]), FolderRef::Id("f-gone"))
        .await
        .unwrap()
        .remove(0)
        .unwrap_err();
    assert_eq!(problem.code(), "ErrorToFolderNotFound");
}

#[tokio::test]
async fn unread_mail_is_found_by_when_it_came_and_any_by_its_message_id() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Old", &ago(3)));
    mailbox.add_item(Mail::message("m-2", "f-inbox", "New", &ago(0)));
    mailbox.add_item(Mail {
        is_read: true,
        ..Mail::message("m-3", "f-inbox", "Read", &ago(5))
    });
    let (_server, client) = start(&mailbox).await;

    let day_ago = crate::models::now_ms() - 24 * 60 * 60 * 1000;
    let unread = client
        .unread_before(FolderRef::Id("f-inbox"), day_ago, 100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unread, ["m-1"]);
    let found = client
        .with_message_id(FolderRef::Id("f-inbox"), "m-2@example.test")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found, ["m-2"]);
    assert!(mailbox.requests("FindItem")[1].contains("&lt;m-2@example.test&gt;"));
    let none = client
        .with_message_id(FolderRef::Distinguished("sentitems"), "m-2@example.test")
        .await
        .unwrap()
        .unwrap();
    assert!(none.is_empty());
}

#[tokio::test]
async fn a_saved_message_keeps_when_it_came_unless_the_server_wont_let_it() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let raw = concat!(
        "From: Bo <bo@example.test>\r\nTo: ana@example.com\r\nSubject: Imported\r\n",
        "Message-ID: <i-1@example.test>\r\n\r\nHello.\r\n"
    )
    .as_bytes();
    let received = "2026-03-02T09:30:00Z";
    let received_ms = chrono::DateTime::parse_from_rfc3339(received)
        .unwrap()
        .timestamp_millis();

    let id = client
        .save_mime(
            FolderRef::Id("f-inbox"),
            raw,
            Saved {
                read: true,
                flagged: true,
                received_ms: Some(received_ms),
            },
        )
        .await
        .unwrap()
        .unwrap();
    let saved = mailbox.item(&id).unwrap();
    assert_eq!(
        (saved.folder.as_str(), saved.subject.as_str()),
        ("f-inbox", "Imported")
    );
    assert_eq!(saved.received, received);
    assert!(saved.is_read && saved.flagged && !saved.is_draft);
    // In the schema's order: MIME, properties, flag.
    let request = &mailbox.requests("CreateItem")[0];
    let at = |text: &str| {
        request
            .find(text)
            .unwrap_or_else(|| panic!("{text} in {request}"))
    };
    assert!(at("<t:MimeContent>") < at(r#"PropertyTag="0x0E06""#));
    assert!(at(r#"PropertyTag="0x0E06""#) < at(r#"PropertyTag="0x0E07""#));
    assert!(at(r#"PropertyTag="0x0E07""#) < at("<t:Flag>"));
    assert!(request.contains(r#"MessageDisposition="SaveOnly""#));

    // A server that won't take the time saves the message without it.
    mailbox.refuse_delivery_times();
    let id = client
        .save_mime(
            FolderRef::Id("f-inbox"),
            raw,
            Saved {
                read: false,
                flagged: false,
                received_ms: Some(received_ms),
            },
        )
        .await
        .unwrap()
        .unwrap();
    let saved = mailbox.item(&id).unwrap();
    assert!(!saved.is_read && !saved.flagged && !saved.is_draft);
    assert_ne!(saved.received, received);
    let requests = mailbox.requests("CreateItem");
    assert_eq!(requests.len(), 3);
    assert!(requests[1].contains("0x0E06") && !requests[2].contains("0x0E06"));
}

#[tokio::test]
async fn a_send_goes_once_with_bcc_beside_the_message() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let raw = concat!(
        "From: Ana <ana@example.com>\r\nTo: bo@example.test\r\nSubject: Plan\r\n",
        "Message-ID: <s-1@example.com>\r\n\r\nHi.\r\n"
    )
    .as_bytes();
    let noted = AtomicUsize::new(0);
    let before = || -> crate::smtp::BeforeEnd {
        noted.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    };

    client
        .send_message(raw, &ids(&["cy@example.test"]), &before)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(noted.load(Ordering::SeqCst), 1);
    let sent = mailbox.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].bcc, ["cy@example.test"]);
    assert!(sent[0].saved && sent[0].mime.contains("Subject: Plan"));
    let request = &mailbox.requests("CreateItem")[0];
    assert!(request.contains(r#"MessageDisposition="SendAndSaveCopy""#));
    assert!(request.contains(
        r#"<m:SavedItemFolderId><t:DistinguishedFolderId Id="sentitems"/></m:SavedItemFolderId>"#
    ));
    let copies = mailbox.items_in("f-sent");
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].message_id, "<s-1@example.com>");

    // An answer that never comes leaves the send uncertain: it isn't sent
    // again.
    mailbox.hang_up_on("CreateItem");
    let error = client.send_message(raw, &[], &before).await.unwrap_err();
    assert!(matches!(error, CoreError::SendUncertain(_)), "{error:?}");
    assert_eq!(noted.load(Ordering::SeqCst), 2);
    assert_eq!(mailbox.requests("CreateItem").len(), 2);

    // What the server turned down before it went fails; what passes waits;
    // anything else may have gone.
    for (code, failed) in [
        ("ErrorMessageSizeExceeded", "refused"),
        ("ErrorMailboxStoreUnavailable", "network"),
        ("ErrorServerBusy", "limited"),
        ("ErrorInternalServerError", "uncertain"),
    ] {
        mailbox.refuse("CreateItem", code);
        let problem = client
            .send_message(raw, &[], &before)
            .await
            .unwrap()
            .unwrap_err();
        let error = client.send_failure(problem);
        let kind = match error {
            CoreError::ExchangeRefused(_) => "refused",
            CoreError::Network(_) => "network",
            CoreError::RateLimited { .. } => "limited",
            CoreError::SendUncertain(_) => "uncertain",
            ref other => panic!("{other:?}"),
        };
        assert_eq!(kind, failed, "{code}: {error:?}");
    }
    assert_eq!(mailbox.sent().len(), 1);
}

#[tokio::test]
async fn a_receipt_is_taken_back_as_the_message_is_now_and_one_sent_keeps_no_copy() {
    let mailbox = Mailbox::new();
    mailbox.add_item(asking("m-1", "Plan"));
    mailbox.change_item("m-1", |_| {});
    let (_server, client) = start(&mailbox).await;

    client.suppress_read_receipt("m-1").await.unwrap().unwrap();
    assert_eq!(mailbox.suppressed(), ["m-1"]);
    assert_eq!(mailbox.operations(), ["GetItem", "CreateItem"]);
    let request = &mailbox.requests("CreateItem")[0];
    assert!(request.contains(r#"<t:ReferenceItemId Id="m-1" ChangeKey="k2"/>"#));
    assert!(!request.contains("MessageDisposition"), "{request}");
    // Nothing waits once it's taken back, nor for mail that's gone.
    for (id, code) in [
        ("m-1", "ErrorReadReceiptNotPending"),
        ("gone", "ErrorItemNotFound"),
    ] {
        let problem = client.suppress_read_receipt(id).await.unwrap().unwrap_err();
        assert_eq!(problem.code(), code);
    }

    let receipt = concat!(
        "From: ana@example.com\r\nTo: bo@example.test\r\nSubject: Read: Plan\r\n",
        "Content-Type: multipart/report; report-type=disposition-notification; boundary=b\r\n\r\n",
        "--b--\r\n"
    )
    .as_bytes();
    let nothing = || -> crate::smtp::BeforeEnd { Box::pin(async { Ok(()) }) };
    client
        .send_read_receipt(receipt, &nothing)
        .await
        .unwrap()
        .unwrap();
    let sent = mailbox.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].class.as_deref(), Some("REPORT.IPM.Note.IPNRN"));
    assert!(!sent[0].saved);
    assert!(mailbox.items_in("f-sent").is_empty());
}

#[tokio::test]
async fn folders_are_made_renamed_and_deleted_with_what_they_hold() {
    let mailbox = Mailbox::new();
    let (_server, client) = start(&mailbox).await;
    let top = FolderRef::Distinguished("msgfolderroot");

    let projects = client
        .create_folder(top, "Projects")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mailbox.folder(&projects).unwrap().parent, ROOT);
    let year = client
        .create_folder(FolderRef::Id(&projects), "2026")
        .await
        .unwrap()
        .unwrap();
    client.create_folder(top, "Old").await.unwrap().unwrap();
    let problem = client
        .create_folder(top, "projects")
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(problem.code(), "ErrorFolderExists");

    let before = mailbox.operations().len();
    client
        .rename_folder(&projects, "Work")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mailbox.folder(&projects).unwrap().name, "Work");
    assert_eq!(
        mailbox.operations()[before..],
        ["GetFolder", "UpdateFolder"]
    );
    assert!(
        mailbox.requests("UpdateFolder")[0]
            .contains(&format!(r#"<t:FolderId Id="{projects}" ChangeKey="c"/>"#))
    );
    let problem = client
        .rename_folder(&projects, "old")
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(problem.code(), "ErrorFolderExists");

    // A folder goes for good, with the folders and mail in it.
    mailbox.add_item(Mail::message("m-1", &year, "Plan", &ago(1)));
    client.delete_folder(&projects).await.unwrap().unwrap();
    assert!(mailbox.folder(&projects).is_none() && mailbox.folder(&year).is_none());
    assert!(mailbox.item("m-1").is_none());
    assert_eq!(
        mailbox.deletions(),
        [
            (projects.clone(), "HardDelete".to_owned()),
            (year, "HardDelete".to_owned())
        ]
    );
    let problem = client.delete_folder(&projects).await.unwrap().unwrap_err();
    assert_eq!(problem.code(), "ErrorFolderNotFound");
}

#[tokio::test]
async fn refusals_tell_what_passes_from_what_answers_the_same_again() {
    let mailbox = Mailbox::new();
    mailbox.add_item(Mail::message("m-1", "f-inbox", "Plan", &ago(1)));
    let (_server, client) = start(&mailbox).await;
    for (code, passes) in [
        ("ErrorMailboxStoreUnavailable", true),
        ("ErrorQuotaExceeded", false),
        ("ErrorAccessDenied", false),
    ] {
        mailbox.refuse("UpdateItem", code);
        let problem = first(
            client
                .mark_items(&marked(&["m-1"], Marks::READ))
                .await
                .unwrap(),
        )
        .unwrap_err();
        let error = client.refusal(problem);
        match error {
            CoreError::Network(_) => assert!(passes, "{code}"),
            CoreError::ExchangeRefused(_) => assert!(!passes, "{code}"),
            other => panic!("{code}: {other:?}"),
        }
    }
    mailbox.refuse("UpdateItem", "ErrorServerBusy");
    let problem = first(
        client
            .mark_items(&marked(&["m-1"], Marks::READ))
            .await
            .unwrap(),
    )
    .unwrap_err();
    assert!(matches!(
        client.refusal(problem),
        CoreError::RateLimited { .. }
    ));
    assert!(!mailbox.item("m-1").unwrap().is_read);
}
