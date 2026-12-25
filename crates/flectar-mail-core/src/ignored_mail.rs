//! Conversations the user ignores, and messages whose replies they ignore.
//! Mail that arrives there is read at once, so it shows no notification.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension};

use crate::{Core, Result, events::CoreEvent};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IgnoredMail {
    pub threads: HashSet<i64>,
    /// The messages whose replies are ignored.
    pub replies: HashSet<i64>,
}

impl Core {
    pub async fn ignored_mail(&self) -> Result<IgnoredMail> {
        self.db
            .read(|conn| {
                Ok(IgnoredMail {
                    threads: ids(conn, "SELECT thread_id FROM ignored_threads")?,
                    replies: ids(conn, "SELECT message_id FROM ignored_replies")?,
                })
            })
            .await
    }

    /// Ignores what arrives in the conversation from now on, or no longer.
    pub async fn ignore_thread(&self, thread_id: i64, ignored: bool) -> Result<()> {
        let statement = if ignored {
            "INSERT OR IGNORE INTO ignored_threads (thread_id) VALUES (?1)"
        } else {
            "DELETE FROM ignored_threads WHERE thread_id = ?1"
        };
        self.db
            .write(move |conn| {
                conn.execute(statement, [thread_id])?;
                Ok(())
            })
            .await?;
        self.bus.emit(CoreEvent::MailUpdated {
            thread_ids: vec![thread_id],
        });
        Ok(())
    }

    /// Ignores what answers the message from now on, or no longer.
    pub async fn ignore_replies(&self, message_id: i64, ignored: bool) -> Result<()> {
        let statement = if ignored {
            "INSERT OR IGNORE INTO ignored_replies (message_id) VALUES (?1)"
        } else {
            "DELETE FROM ignored_replies WHERE message_id = ?1"
        };
        self.db
            .write(move |conn| {
                conn.execute(statement, [message_id])?;
                Ok(())
            })
            .await
    }
}

fn ids(conn: &Connection, query: &str) -> Result<HashSet<i64>> {
    Ok(conn
        .prepare(query)?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The conversation of `message_id` when the user ignores it, or a message
/// that this one answers, directly or further down.
pub(crate) fn ignored_arrival(conn: &Connection, message_id: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT m.thread_id FROM messages m
             WHERE m.id = ?1 AND m.thread_id IS NOT NULL
               AND m.is_draft = 0 AND m.is_outgoing = 0
               AND (EXISTS (SELECT 1 FROM ignored_threads ignored
                            WHERE ignored.thread_id = m.thread_id)
                    OR EXISTS (SELECT 1 FROM ignored_replies ignored
                               JOIN messages answered ON answered.id = ignored.message_id
                               JOIN message_refs mr ON mr.ref_message_id = answered.message_id
                               WHERE mr.message_id = m.id
                                 AND answered.account_id = m.account_id))",
            [message_id],
            |row| row.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::testutil,
        rules::{Arrival, Sorter},
    };

    /// A mailbox with two messages in one conversation, the second of them a
    /// reply to the first, and what the user ignores in it.
    fn mailbox(ignored: &str) -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread_id, first) = testutil::seed_message(&conn, "ana@example.com", "Plans", false);
        let (_, reply) = testutil::seed_message(&conn, "sam@example.com", "Re: Plans", false);
        assert_eq!((thread_id, first, reply), (1, 1, 2));
        conn.execute_batch(&format!(
            "UPDATE messages SET thread_id = 1;
             INSERT INTO message_refs (message_id, ref_message_id) VALUES (2, 'mid-1');
             {ignored}"
        ))
        .unwrap();
        conn
    }

    /// Whether `message_id` arrives read and without a notification.
    fn arrives_quietly(conn: &mut Connection, message_id: i64) -> bool {
        let tx = conn.transaction().unwrap();
        let sorted = Sorter::load(&tx, 1)
            .unwrap()
            .arrived(&tx, message_id, Arrival::default())
            .unwrap();
        tx.commit().unwrap();
        let read: bool = conn
            .query_row(
                "SELECT is_read FROM messages WHERE id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sorted.silent(), read);
        read
    }

    #[test]
    fn mail_in_an_ignored_conversation_arrives_read() {
        let ignored = "INSERT INTO ignored_threads (thread_id) VALUES (1);";
        assert!(arrives_quietly(&mut mailbox(ignored), 2));
        assert!(!arrives_quietly(&mut mailbox(""), 2));
    }

    #[test]
    fn only_the_replies_to_a_message_are_ignored_with_it() {
        let to_the_first = "INSERT INTO ignored_replies (message_id) VALUES (1);";
        let mut conn = mailbox(to_the_first);
        assert!(arrives_quietly(&mut conn, 2));
        assert!(!arrives_quietly(&mut conn, 1));

        let to_the_second = "INSERT INTO ignored_replies (message_id) VALUES (2);";
        assert!(!arrives_quietly(&mut mailbox(to_the_second), 2));
    }

    #[tokio::test]
    async fn what_is_ignored_can_be_taken_back() {
        let folder = tempfile::tempdir().unwrap();
        let core = Core::start(crate::config::Paths::for_tests(folder.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                testutil::seed_message(conn, "ana@example.com", "Plans", false);
                Ok(())
            })
            .await
            .unwrap();

        core.ignore_thread(1, true).await.unwrap();
        core.ignore_thread(1, true).await.unwrap();
        core.ignore_replies(1, true).await.unwrap();
        let ignored = core.ignored_mail().await.unwrap();
        assert_eq!(ignored.threads, HashSet::from([1]));
        assert_eq!(ignored.replies, HashSet::from([1]));

        core.ignore_thread(1, false).await.unwrap();
        core.ignore_replies(1, false).await.unwrap();
        assert_eq!(core.ignored_mail().await.unwrap(), IgnoredMail::default());
    }
}
