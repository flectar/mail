//! The recipients that the mail server refused though it took the message.

use crate::error::Result;
use crate::models::{Address, MessageDetail, PartlyRefused, RefusedAsAddressed, RefusedRecipient};
use rusqlite::{Connection, OptionalExtension, params};

/// Keep that the server refused these recipients of the message. One that is
/// known already stays as it is, so the user hears of it once.
pub fn note(conn: &Connection, message_id: i64, refused: &[RefusedRecipient]) -> Result<()> {
    let mut statement = conn.prepare_cached(
        "INSERT INTO refused_recipients (message_id, recipient, reason) VALUES (?1, ?2, ?3)
         ON CONFLICT (message_id, recipient) DO NOTHING",
    )?;
    for recipient in refused {
        statement.execute(params![message_id, recipient.email, recipient.reason])?;
    }
    Ok(())
}

/// The message is a draft again, or goes out anew: what was said of it before
/// is over.
pub fn forget(conn: &Connection, message_id: i64) -> Result<()> {
    conn.execute(
        "DELETE FROM refused_recipients WHERE message_id = ?1",
        params![message_id],
    )?;
    Ok(())
}

/// Whom the server refused of the message.
pub fn of(conn: &Connection, message_id: i64) -> Result<Vec<RefusedRecipient>> {
    let mut statement = conn.prepare_cached(
        "SELECT recipient, reason FROM refused_recipients
         WHERE message_id = ?1 ORDER BY recipient",
    )?;
    Ok(statement
        .query_map([message_id], |row| {
            Ok(RefusedRecipient {
                email: row.get(0)?,
                reason: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// The same people as the message addressed them. One it doesn't name counts
/// as a blind copy, which the others mustn't see.
pub fn as_addressed(conn: &Connection, message_id: i64) -> Result<RefusedAsAddressed> {
    let mut left = of(conn, message_id)?;
    let named = conn
        .query_row(
            "SELECT to_json, cc_json, bcc_json FROM messages WHERE id = ?1",
            [message_id],
            |row| {
                Ok([
                    super::parse_addrs(&row.get::<_, String>(0)?, 0)?,
                    super::parse_addrs(&row.get::<_, String>(1)?, 1)?,
                    super::parse_addrs(&row.get::<_, String>(2)?, 2)?,
                ])
            },
        )
        .optional()?
        .unwrap_or_default();
    let [to, cc, mut bcc] = named.map(|field| {
        let mut refused = Vec::<Address>::new();
        for address in field {
            let found = left
                .iter()
                .position(|one| one.email.eq_ignore_ascii_case(address.email.trim()));
            if let Some(found) = found {
                left.remove(found);
                refused.push(address);
            }
        }
        refused
    });
    bcc.extend(left.into_iter().map(|one| Address {
        name: None,
        email: one.email,
    }));
    Ok(RefusedAsAddressed { to, cc, bcc })
}

/// The messages whose notice the user hasn't closed, oldest first.
pub fn untold(conn: &Connection) -> Result<Vec<PartlyRefused>> {
    let mut statement = conn.prepare(
        "SELECT message_id, recipient, reason FROM refused_recipients
         WHERE told = 0 ORDER BY message_id, recipient",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            RefusedRecipient {
                email: row.get(1)?,
                reason: row.get(2)?,
            },
        ))
    })?;
    let mut messages = Vec::<PartlyRefused>::new();
    for row in rows {
        let (message_id, recipient) = row?;
        match messages.last_mut() {
            Some(last) if last.message_id == message_id => last.recipients.push(recipient),
            _ => messages.push(PartlyRefused {
                message_id,
                recipients: vec![recipient],
            }),
        }
    }
    Ok(messages)
}

/// The user closed the notice of the message.
pub fn told(conn: &Connection, message_id: i64) -> Result<()> {
    conn.execute(
        "UPDATE refused_recipients SET told = 1 WHERE message_id = ?1",
        params![message_id],
    )?;
    Ok(())
}

/// Fill in the refused recipients of messages.
pub(crate) fn attach(conn: &Connection, details: &mut [MessageDetail]) -> Result<()> {
    for detail in details {
        detail.refused_recipients = of(conn, detail.id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{repo::messages, testutil};

    fn refused(email: &str, reason: &str) -> RefusedRecipient {
        RefusedRecipient {
            email: email.into(),
            reason: reason.into(),
        }
    }

    #[test]
    fn refused_recipients_show_on_their_message_and_leave_with_it() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO threads (id, account_id, subject_norm, last_message_at)
                 VALUES (10, 1, 'plan', 1);
             INSERT INTO messages (id, thread_id, account_id, folder_id, subject, from_addr,
                                   date, is_outgoing)
                 VALUES (100, 10, 1, 1, 'Plan', 'me@test.dev', 1, 1),
                        (101, 10, 1, 1, 'Plan', 'me@test.dev', 2, 1);",
        )
        .unwrap();
        let ana = refused("ana@example.com", "550 5.1.1 No such user");
        let ben = refused("ben@example.com", "452 4.4.5 Try again later");
        note(&conn, 100, &[ben.clone(), ana.clone()]).unwrap();
        note(&conn, 101, std::slice::from_ref(&ana)).unwrap();
        let shown = |id| messages::detail(&conn, id).unwrap().refused_recipients;
        assert_eq!(shown(100), [ana.clone(), ben.clone()]);
        assert_eq!(untold(&conn).unwrap().len(), 2);

        told(&conn, 100).unwrap();
        // Found again, as at the release of a held message: told already.
        note(&conn, 100, &[refused("ANA@example.com", "550 again")]).unwrap();
        let left = untold(&conn).unwrap();
        assert_eq!(
            left,
            [PartlyRefused {
                message_id: 101,
                recipients: vec![ana.clone()]
            }]
        );
        assert_eq!(shown(100), [ana, ben]);

        forget(&conn, 100).unwrap();
        assert!(shown(100).is_empty());
        conn.execute("DELETE FROM messages WHERE id = 101", [])
            .unwrap();
        assert!(untold(&conn).unwrap().is_empty());
    }

    #[test]
    fn a_refused_recipient_keeps_their_field_and_a_blind_copy_stays_one() {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        conn.execute_batch(
            r#"INSERT INTO messages (id, account_id, folder_id, subject, from_addr, date,
                                     to_json, cc_json, bcc_json)
               VALUES (100, 1, 1, 'Plan', 'me@test.dev', 1,
                       '[{"name":"Ana Ruiz","email":"Ana@example.com"},
                         {"name":null,"email":"eva@example.com"}]',
                       '[{"name":null,"email":"cem@example.com"}]',
                       '[{"name":"Ben","email":"ben@example.com"}]');"#,
        )
        .unwrap();
        let all = ["ana", "ben", "cem", "zoe"]
            .map(|name| refused(&format!("{name}@example.com"), "550 5.1.1 No such user"));
        note(&conn, 100, &all).unwrap();
        let emails =
            |field: Vec<Address>| field.into_iter().map(|one| one.email).collect::<Vec<_>>();
        let found = as_addressed(&conn, 100).unwrap();
        assert_eq!(found.to[0].name.as_deref(), Some("Ana Ruiz"));
        assert_eq!(emails(found.to), ["Ana@example.com"]);
        assert_eq!(emails(found.cc), ["cem@example.com"]);
        // The message doesn't name Zoe.
        assert_eq!(emails(found.bcc), ["ben@example.com", "zoe@example.com"]);

        // Nobody whom the server refused is learned as a contact.
        assert_eq!(
            super::super::contacts::record_sent_recipients(&conn, 1, 100, 500).unwrap(),
            1
        );
    }
}
