use super::*;
use crate::db::testutil;
use crate::mime::parse_header_block;
use crate::models::{DoubtReason, FailedChecks, SenderVerification};

const FAILED: &str = "Authentication-Results: mx.google.com; \
                      spf=fail smtp.mailfrom=shop.example; dkim=none\r\n";

fn headers(field: &str) -> ParsedHeaders {
    let raw = format!("{field}From: hello@shop.example\r\nMessage-ID: <one@shop.example>\r\n\r\n");
    parse_header_block(raw.as_bytes()).unwrap()
}

fn unconfirmed() -> SenderDoubt {
    SenderDoubt {
        reason: DoubtReason::Unconfirmed,
        failed: FailedChecks {
            spf: true,
            ..FailedChecks::default()
        },
    }
}

/// A message in the Inbox of a Gmail account over IMAP.
fn gmail() -> (Connection, i64) {
    let conn = testutil::conn();
    testutil::seed_account(&conn);
    conn.execute(
        "UPDATE accounts SET incoming_host = 'imap.gmail.com' WHERE id = 1",
        [],
    )
    .unwrap();
    let (_, id) = testutil::seed_message(&conn, "hello@shop.example", "Hi", false);
    (conn, id)
}

fn detail(conn: &Connection, id: i64) -> Option<SenderDoubt> {
    super::super::messages::detail(conn, id)
        .unwrap()
        .sender_doubt
}

#[test]
fn a_doubt_is_kept_apart_from_who_is_confirmed() {
    let (conn, id) = gmail();
    assert_eq!(detail(&conn, id), None);
    note(&conn, id, &headers(FAILED)).unwrap();
    assert_eq!(detail(&conn, id), Some(unconfirmed()));
    let shown = super::super::messages::detail(&conn, id).unwrap();
    assert_eq!(shown.sender_verification, SenderVerification::None);
    let confirmed: String = conn
        .query_row("SELECT sender_verification FROM messages", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(confirmed, "");

    // A header that lacks the field says nothing new, and one that has it
    // counts.
    note(&conn, id, &headers("")).unwrap();
    assert_eq!(detail(&conn, id), Some(unconfirmed()));
    let passed = "Authentication-Results: mx.google.com; spf=pass smtp.mailfrom=shop.example\r\n";
    note(&conn, id, &headers(passed)).unwrap();
    assert_eq!(detail(&conn, id), None);
}

#[test]
fn only_the_accounts_own_server_counts() {
    let elsewhere = FAILED.replace("mx.google.com", "mx.example.net");
    let unreadable = format!("{}; spf\r\n", FAILED.trim_end());
    let (conn, id) = gmail();
    note(&conn, id, &headers(&elsewhere)).unwrap();
    assert_eq!(detail(&conn, id), None);

    // The server's name opens the field, so it counts when the rest doesn't
    // read.
    note(&conn, id, &headers(&unreadable)).unwrap();
    let reason = detail(&conn, id).map(|doubt| doubt.reason);
    assert_eq!(reason, Some(DoubtReason::Unclear));

    // A message this app put in the account wasn't received there.
    let (conn, id) = gmail();
    let copied = headers(FAILED);
    super::super::messages::note_copied_authentication_results(
        &conn,
        1,
        copied.authentication_stamp.as_ref(),
    )
    .unwrap();
    note(&conn, id, &copied).unwrap();
    assert_eq!(detail(&conn, id), None);

    let (conn, id) = gmail();
    conn.execute("UPDATE accounts SET incoming_host = 'mail.example.net'", [])
        .unwrap();
    note(&conn, id, &headers(FAILED)).unwrap();
    assert_eq!(detail(&conn, id), None);
}

#[test]
fn microsofts_field_counts_with_and_without_its_name() {
    let (conn, id) = gmail();
    conn.execute("UPDATE accounts SET provider = 'microsoft'", [])
        .unwrap();
    for name in ["", "mx.microsoft.com 1; "] {
        conn.execute("DELETE FROM sender_doubts", []).unwrap();
        let field = format!(
            "Authentication-Results: {name}spf=fail (sender IP is 192.0.2.1)\r\n \
             smtp.mailfrom=shop.example; dkim=none (message not signed)\r\n \
             header.d=none;dmarc=none action=none\r\n \
             header.from=shop.example;compauth=fail reason=001\r\n"
        );
        note(&conn, id, &headers(&field)).unwrap();
        assert_eq!(detail(&conn, id), Some(unconfirmed()), "{name}");
    }
}

#[test]
fn sent_mail_drafts_and_mail_on_this_device_have_no_line() {
    let changes = [
        ("inbox", "", true),
        ("spam", "UPDATE folders SET role = 'spam'", true),
        ("sent", "UPDATE folders SET role = 'sent'", false),
        (
            "also in sent",
            "INSERT INTO folders (id, account_id, path, role) VALUES (2, 1, 'Sent', 'sent');
             INSERT INTO message_folders (message_id, folder_id) SELECT id, 2 FROM messages",
            false,
        ),
        ("a draft", "UPDATE messages SET is_draft = 1", false),
        (
            "on this device",
            "INSERT INTO accounts (id, mail_protocol, created_at) VALUES (2, 'local', 0);
             UPDATE messages SET account_id = 2",
            false,
        ),
    ];
    for (place, change, shown) in changes {
        let (conn, id) = gmail();
        note(&conn, id, &headers(FAILED)).unwrap();
        conn.execute_batch(change).unwrap();
        assert_eq!(detail(&conn, id).is_some(), shown, "{place}");
    }
}

#[test]
fn an_older_message_has_its_header_read_once() {
    let (conn, id) = gmail();
    assert_eq!(header_to_read(&conn, id).unwrap(), None);
    conn.execute("UPDATE messages SET raw_path = '/kept.eml'", [])
        .unwrap();
    assert_eq!(
        header_to_read(&conn, id).unwrap().as_deref(),
        Some("/kept.eml")
    );
    // Also when it says nothing against the sender.
    assert_eq!(note_read(&conn, id, &headers("")).unwrap(), None);
    assert_eq!(header_to_read(&conn, id).unwrap(), None);

    conn.execute("DELETE FROM sender_doubts", []).unwrap();
    let read = note_read(&conn, id, &headers(FAILED)).unwrap();
    assert_eq!(read, Some(unconfirmed()));
    assert_eq!(header_to_read(&conn, id).unwrap(), None);
    assert_eq!(detail(&conn, id), Some(unconfirmed()));

    // Nor is the file of a message whose header arrived with it.
    conn.execute("DELETE FROM sender_doubts", []).unwrap();
    let passed = "Authentication-Results: mx.google.com; spf=pass smtp.mailfrom=shop.example\r\n";
    note(&conn, id, &headers(passed)).unwrap();
    assert_eq!(header_to_read(&conn, id).unwrap(), None);
    assert_eq!(detail(&conn, id), None);

    // It goes with the message.
    super::super::messages::delete(&conn, id).unwrap();
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM sender_doubts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
}
