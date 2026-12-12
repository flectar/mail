//! Thread resolution: References/In-Reply-To first (JWZ-lite), then a
//! normalized-subject fallback within a 14-day window, else a new thread.

use crate::db::repo;
use crate::error::Result;
use crate::mime::{ParsedHeaders, base_subject};
use rusqlite::Connection;

const SUBJECT_WINDOW_MS: i64 = 14 * 24 * 3600 * 1000;

pub fn resolve_thread(
    conn: &Connection,
    account_id: i64,
    headers: &ParsedHeaders,
    date_ms: i64,
) -> Result<i64> {
    let (subject_norm, subject_marks_reply) = base_subject(&headers.subject);

    if !headers.references.is_empty()
        && let Some(tid) = repo::threads::by_references(conn, account_id, &headers.references)?
    {
        return Ok(tid);
    }

    // Subject fallback only for replies (has a Re:-style prefix) or when
    // references exist but matched nothing yet.
    let looks_like_reply = subject_marks_reply || !headers.references.is_empty();
    if looks_like_reply
        && !subject_norm.is_empty()
        && let Some(tid) =
            repo::threads::by_subject(conn, account_id, &subject_norm, date_ms - SUBJECT_WINDOW_MS)?
    {
        return Ok(tid);
    }

    repo::threads::create(conn, account_id, None, &subject_norm)
}

#[cfg(test)]
mod tests {
    use crate::db::{repo, testutil};
    use crate::sync::ingest::{Delivery, Importer};
    use rusqlite::Connection;

    /// The thread a message without References lands in when it arrives on
    /// `day` of September, in a sync of its own.
    fn arrive(conn: &Connection, day: u32, from: &str, subject: &str) -> i64 {
        let raw = format!(
            "From: {from}\r\n\
             To: me@test.dev\r\n\
             Subject: {subject}\r\n\
             Message-ID: <{day}@mail.example>\r\n\
             Date: {day:02} Sep 2026 12:00:00 +0000\r\n\
             \r\n\
             body\r\n"
        );
        let parsed = crate::mime::parse_message(raw.as_bytes()).unwrap();
        let imported = Importer::new(conn, 1)
            .unwrap()
            .insert(
                conn,
                &parsed.headers,
                &Delivery {
                    folder_id: 1,
                    folder_role: Some("inbox"),
                    uid: Some(i64::from(day)),
                    received_ms: None,
                    seen: false,
                    flagged: false,
                    draft: false,
                    has_attachments: false,
                    size: None,
                    receipt_handled: false,
                },
            )
            .unwrap();
        repo::threads::recompute(conn, imported.thread_id).unwrap();
        imported.thread_id
    }

    #[test]
    fn a_tag_alone_does_not_make_mail_a_reply() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        // Two shops name themselves in a tag and say the same after it.
        let first = arrive(
            &conn,
            1,
            "orders@shop-a.example",
            "[Shop A] Your order has shipped",
        );
        let second = arrive(
            &conn,
            2,
            "orders@shop-b.example",
            "[Shop B] Your order has shipped",
        );
        assert_ne!(first, second);
        // Nor does the same subject twice, with a tag as without one.
        let third = arrive(
            &conn,
            3,
            "orders@shop-a.example",
            "[Shop A] Your order has shipped",
        );
        assert_ne!(first, third);
        let plain = arrive(&conn, 4, "orders@shop-c.example", "Your invoice");
        assert_ne!(
            plain,
            arrive(&conn, 5, "orders@shop-c.example", "Your invoice")
        );
    }

    #[test]
    fn a_reply_without_references_joins_its_thread_by_subject() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let thread = arrive(&conn, 1, "ana@example.com", "[team] Standup");
        for (day, subject) in [
            (2, "Re: [team] Standup"),
            (3, "Fwd: Standup"),
            // Lists that write their tags before the prefix.
            (4, "[team] Re: Standup"),
            (5, "[lists] [team] Re: Standup"),
            (6, "Re: [team] Re: Standup"),
        ] {
            assert_eq!(
                arrive(&conn, day, "bob@example.com", subject),
                thread,
                "{subject}"
            );
        }
    }

    #[test]
    fn a_reply_or_forward_in_another_language_joins_its_thread_by_subject() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let thread = arrive(&conn, 1, "ana@example.com", "Budget 2027");
        for (day, subject) in [
            (2, "AW: Budget 2027"),
            (3, "WG: AW: Budget 2027"),
            (4, "RV: Budget 2027"),
            (5, "TR : Budget 2027"),
            (6, "R: I: Budget 2027"),
            (7, "RES: ENC: Budget 2027"),
            (8, "YNT: Budget 2027"),
            (9, "Antw: Budget 2027"),
            (10, "SV: VS: Budget 2027"),
            (11, "答复: Budget 2027"),
            // 回复：Budget 2027, and İLT: Budget 2027 in a Turkish charset.
            (12, "=?UTF-8?B?5Zue5aSN77yaQnVkZ2V0IDIwMjc=?="),
            (13, "=?ISO-8859-9?Q?=DDLT=3A_Budget_2027?="),
        ] {
            assert_eq!(
                arrive(&conn, day, "bob@example.com", subject),
                thread,
                "{subject}"
            );
        }
        // A lone lower-case letter is no prefix, so this is new mail.
        assert_ne!(
            arrive(&conn, 14, "bob@example.com", "r: Budget 2027"),
            thread
        );
    }
}
