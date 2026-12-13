//! Thread resolution: References/In-Reply-To first (JWZ-lite) for mail that
//! keeps to the topic, then a normalized-subject fallback within a 14-day
//! window, else a new thread.

use crate::db::repo;
use crate::db::repo::messages::MessageRow;
use crate::error::Result;
use crate::mime::{ParsedHeaders, base_subject, subject_topic};
use rusqlite::{Connection, OptionalExtension, params};

const SUBJECT_WINDOW_MS: i64 = 14 * 24 * 3600 * 1000;

pub fn resolve_thread(
    conn: &Connection,
    account_id: i64,
    headers: &ParsedHeaders,
    date_ms: i64,
) -> Result<i64> {
    let found = existing_thread(
        conn,
        account_id,
        &headers.subject,
        &headers.references,
        date_ms,
        None,
    )?;
    match found {
        Some(tid) => Ok(tid),
        None => repo::threads::create(conn, account_id, None, &base_subject(&headers.subject).0),
    }
}

/// The thread a reply written here to `parent` belongs in: the one it would
/// join on arrival, so the parent's while it keeps to the parent's topic.
/// None when it starts a thread of its own. `draft` is the reply once saved.
pub(crate) fn reply_thread(
    conn: &Connection,
    parent: &MessageRow,
    subject: &str,
    date_ms: i64,
    draft: Option<i64>,
) -> Result<Option<i64>> {
    if let Some(tid) = parent.thread_id
        && keeps_to(&subject_topic(subject), &parent.subject)
    {
        return Ok(Some(tid));
    }
    let (references, in_reply_to) = repo::messages::reply_headers(conn, parent.id)?;
    let mut ids = Vec::with_capacity(references.len() + 1);
    for id in in_reply_to.into_iter().chain(references) {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    existing_thread(conn, parent.account_id, subject, &ids, date_ms, draft)
}

/// Move reply draft `draft_id` to the thread its subject belongs in now, see
/// [`reply_thread`]: out of the conversation when it turns to a new topic,
/// back when it turns back. A draft with a thread to itself keeps it. Gives
/// the thread the draft left.
pub(crate) fn place_reply_draft(
    conn: &Connection,
    draft_id: i64,
    date_ms: i64,
) -> Result<Option<i64>> {
    let Some(draft) = repo::messages::get_row(conn, draft_id)? else {
        return Ok(None);
    };
    let parent_id: Option<i64> = conn
        .query_row(
            "SELECT in_reply_to_message_id FROM drafts_meta WHERE message_id = ?1",
            params![draft_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(parent) = parent_id
        .map(|id| repo::messages::get_row(conn, id))
        .transpose()?
        .flatten()
        .filter(|parent| parent.account_id == draft.account_id)
    else {
        return Ok(None);
    };
    let target = match reply_thread(conn, &parent, &draft.subject, date_ms, Some(draft_id))? {
        Some(tid) => tid,
        None => match draft.thread_id {
            Some(tid) if !shared(conn, tid, draft_id)? => tid,
            _ => repo::threads::create(
                conn,
                draft.account_id,
                None,
                &base_subject(&draft.subject).0,
            )?,
        },
    };
    if draft.thread_id == Some(target) {
        return Ok(None);
    }
    conn.execute(
        "UPDATE messages SET thread_id = ?2 WHERE id = ?1",
        params![draft_id, target],
    )?;
    if let Some(left) = draft.thread_id {
        repo::threads::recompute(conn, left)?;
    }
    Ok(draft.thread_id)
}

/// Whether thread `thread_id` has a message besides `message_id`.
fn shared(conn: &Connection, thread_id: i64, message_id: i64) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM messages WHERE thread_id = ?1 AND id <> ?2)",
        params![thread_id, message_id],
        |row| row.get(0),
    )?)
}

/// The thread a message with `subject` that refers to the Message-IDs in
/// `references`, In-Reply-To first, joins, if one is here already. Message
/// `besides` is the one to place, when it is stored already.
fn existing_thread(
    conn: &Connection,
    account_id: i64,
    subject: &str,
    references: &[String],
    date_ms: i64,
    besides: Option<i64>,
) -> Result<Option<i64>> {
    // A message joins the thread of a message it shares an ID with only when
    // the two keep to one topic, as RFC 8621 section 3 suggests. So a reply
    // to an old message that starts something new gets a thread of its own.
    if !references.is_empty() {
        let topic = subject_topic(subject);
        let on_topic = |other: &str| keeps_to(&topic, other);
        if let Some(tid) =
            repo::threads::by_references(conn, account_id, references, besides, on_topic)?
        {
            return Ok(Some(tid));
        }
    }

    // Subject fallback only for replies (has a Re:-style prefix) or when
    // references exist but matched nothing on topic.
    let (subject_norm, subject_marks_reply) = base_subject(subject);
    let looks_like_reply = subject_marks_reply || !references.is_empty();
    if !looks_like_reply || subject_norm.is_empty() {
        return Ok(None);
    }
    repo::threads::by_subject(conn, account_id, &subject_norm, date_ms - SUBJECT_WINDOW_MS)
}

/// Whether a message about `topic`, as [`subject_topic`] gives it, keeps to
/// the topic of one with `subject`. A subject with no topic left, such as a
/// bare "Re:", keeps to any.
fn keeps_to(topic: &str, subject: &str) -> bool {
    let other = subject_topic(subject);
    topic.is_empty() || other.is_empty() || other == topic
}

#[cfg(test)]
mod tests {
    use crate::db::{repo, testutil};
    use crate::sync::ingest::{Delivery, Importer};
    use rusqlite::Connection;

    /// The thread a message without References lands in when it arrives on
    /// `day` of September, in a sync of its own.
    fn arrive(conn: &Connection, day: u32, from: &str, subject: &str) -> i64 {
        answer(conn, day, from, subject, &[])
    }

    /// The same for a message that answers the ones of the `days` given,
    /// oldest first, replying to the last.
    fn answer(conn: &Connection, day: u32, from: &str, subject: &str, days: &[u32]) -> i64 {
        let ids = days
            .iter()
            .map(|day| format!("<{day}@mail.example>"))
            .collect::<Vec<_>>();
        let replies = match ids.last() {
            Some(parent) => format!("In-Reply-To: {parent}\r\nReferences: {}\r\n", ids.join(" ")),
            None => String::new(),
        };
        let raw = format!(
            "From: {from}\r\n\
             To: me@test.dev\r\n\
             Subject: {subject}\r\n\
             Message-ID: <{day}@mail.example>\r\n\
             {replies}\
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

    #[test]
    fn a_reply_with_a_new_subject_starts_a_thread() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let budget = arrive(&conn, 1, "ana@example.com", "Budget 2027");
        assert_eq!(
            answer(&conn, 2, "bob@example.com", "Re: Budget 2027", &[1]),
            budget
        );
        // Bob answers an old message to reach Ana about something else.
        let lunch = answer(&conn, 3, "bob@example.com", "Lunch on Friday?", &[1, 2]);
        assert_ne!(lunch, budget);
        // Each subject then keeps its own replies.
        assert_eq!(
            answer(
                &conn,
                4,
                "ana@example.com",
                "Re: Lunch on Friday?",
                &[1, 2, 3]
            ),
            lunch
        );
        assert_eq!(
            answer(&conn, 5, "ana@example.com", "Re: Budget 2027", &[1, 2]),
            budget
        );
        // A reply that goes back to the old subject goes back to its thread.
        assert_eq!(
            answer(
                &conn,
                6,
                "bob@example.com",
                "Re: Budget 2027",
                &[1, 2, 3, 4]
            ),
            budget
        );
    }

    #[test]
    fn a_reply_keeps_its_thread_through_tags_labels_and_spacing() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let thread = arrive(&conn, 1, "ana@example.com", "[team] Budget 2027");
        for (day, subject) in [
            (2, "AW: Budget 2027"),
            (3, "Re: Budget 2027 [solved]"),
            // A reply prefix this module doesn't know.
            (4, "Отв: Budget 2027"),
            (5, "Undeliverable: Budget 2027"),
            (6, "Re: Budget2027"),
            // A bare prefix keeps to any subject.
            (7, "Re: "),
        ] {
            assert_eq!(
                answer(&conn, day, "bob@example.com", subject, &[1]),
                thread,
                "{subject}"
            );
        }
    }

    #[test]
    fn a_new_subject_finds_its_thread_through_a_reply_that_came_first() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let budget = arrive(&conn, 1, "ana@example.com", "Budget 2027");
        // Ana's answer to Bob's new subject syncs before Bob's message does.
        let lunch = answer(&conn, 3, "ana@example.com", "Re: Lunch on Friday?", &[1, 2]);
        assert_ne!(lunch, budget);
        assert_eq!(
            answer(&conn, 2, "bob@example.com", "Lunch on Friday?", &[1]),
            lunch
        );
    }
}
