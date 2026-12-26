//! Conversations the user ignores, and messages whose replies they ignore.
//! Mail that arrives there is quiet: it shows no notification, and it is
//! marked read unless others share the mailbox.
//!
//! A choice names mail by its Message-IDs, so it outlives the conversation,
//! and a reply is known by its References and In-Reply-To even when a new
//! subject starts a conversation of its own.
//!
//! IMAP and JMAP servers keep the choice for a conversation as the keyword
//! `$muted`, so it holds in other programs too, and `$followed` wins over it
//! (RFC 9979 sections 7.2 and 7.6). Where a server has no such keywords, and
//! in shared mailboxes, whose keywords others see, it stays on this device.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::{
    Core, Result,
    db::repo::{self, accounts::IS_SHARED},
    error::CoreError,
    events::CoreEvent,
    models::RuleAction,
    sync::engine::SyncCmd,
};

const MUTED: &str = "$muted";
const FOLLOWED: &str = "$followed";

/// The keywords this module sets on the server.
pub(crate) const KEYWORDS: [&str; 2] = [MUTED, FOLLOWED];

/// SQL for a choice `c` with a message `m` that belongs to it.
const BELONGS: &str = "ignored_mail c
     JOIN ignored_message_ids i ON i.choice_id = c.id
     JOIN messages m ON m.account_id = c.account_id AND m.message_id = i.message_id";

/// SQL for the choices that rest, as a message of the conversation is
/// followed in the choice's own account.
const RESTING: &str = "(SELECT i.choice_id FROM mute_keywords k
     CROSS JOIN messages followed ON followed.id = k.message_id
     CROSS JOIN messages m ON m.thread_id = followed.thread_id
     CROSS JOIN ignored_message_ids i ON i.message_id = m.message_id
     CROSS JOIN ignored_mail own ON own.id = i.choice_id AND own.account_id = m.account_id
     WHERE k.followed)";

/// The messages whose replies are ignored. CROSS JOIN has SQLite start with
/// the choices, here and in [`ignored_threads`]. Without statistics, which
/// tables that were empty don't have, it could start with the messages
/// instead, and read all of them at every change of mail.
const ANSWERED: &str = "SELECT m.id FROM ignored_mail c
     CROSS JOIN messages m ON m.account_id = c.account_id AND m.message_id = c.replies_to";

/// SQL for the conversations that are ignored now.
fn ignored_threads() -> String {
    format!(
        "SELECT DISTINCT m.thread_id FROM ignored_mail c
         CROSS JOIN ignored_message_ids i ON i.choice_id = c.id
         CROSS JOIN messages m ON m.account_id = c.account_id AND m.message_id = i.message_id
         WHERE c.replies_to IS NULL AND m.thread_id IS NOT NULL AND c.id NOT IN {RESTING}"
    )
}

/// SQL for what the server calls message `m` of account `a` in folder `f`.
/// Null while that isn't known.
const PLACE: &str = "CASE a.mail_protocol WHEN 'jmap' THEN m.jmap_id
     ELSE m.folder_id || ' ' || COALESCE(f.uidvalidity, '') || ' ' || m.uid END";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IgnoredMail {
    pub threads: HashSet<i64>,
    /// The messages whose replies are ignored.
    pub replies: HashSet<i64>,
}

/// What a command to ignore mail did, for [`Core::undo_ignore`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ignoring {
    /// How many conversations it ignored, with those that were already.
    pub conversations: usize,
    choices: Vec<i64>,
    /// The messages that `$followed` was taken off.
    followed: Vec<i64>,
}

impl Core {
    pub async fn ignored_mail(&self) -> Result<IgnoredMail> {
        self.db
            .read(|conn| {
                Ok(IgnoredMail {
                    threads: ids(conn, &ignored_threads(), [])?.into_iter().collect(),
                    replies: ids(conn, ANSWERED, [])?.into_iter().collect(),
                })
            })
            .await
    }

    /// Ignores what arrives in the conversations from now on.
    pub async fn ignore_threads(&self, thread_ids: Vec<i64>) -> Result<Ignoring> {
        let threads = thread_ids.clone();
        let done = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut done = Ignoring::default();
                for thread_id in threads {
                    done.conversations += usize::from(ignore_thread(&tx, thread_id, &mut done)?);
                }
                if done.conversations == 0 {
                    return Err(nameless());
                }
                tx.commit()?;
                Ok(done)
            })
            .await?;
        self.ignored_changed(thread_ids).await;
        Ok(done)
    }

    /// Ignores the conversations no longer, nor what belongs to the same
    /// choice under another subject.
    pub async fn stop_ignoring_threads(&self, thread_ids: Vec<i64>) -> Result<()> {
        let threads = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut changed = thread_ids.iter().copied().collect::<HashSet<_>>();
                for thread_id in thread_ids {
                    for choice in choices_of(&tx, thread_id)? {
                        changed.extend(stop(&tx, choice)?);
                    }
                }
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        self.ignored_changed(threads.into_iter().collect()).await;
        Ok(())
    }

    /// Ignores what answers the message from now on.
    pub async fn ignore_replies(&self, message_id: i64) -> Result<Ignoring> {
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let (account_id, own): (i64, Option<String>) = tx.query_row(
                    "SELECT account_id, message_id FROM messages WHERE id = ?1",
                    [message_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                let own = own.filter(|own| !own.is_empty()).ok_or_else(nameless)?;
                let mut done = Ignoring::default();
                if tx.execute(
                    "INSERT OR IGNORE INTO ignored_mail (account_id, replies_to) VALUES (?1, ?2)",
                    params![account_id, own],
                )? > 0
                {
                    let choice = tx.last_insert_rowid();
                    tx.execute(
                        "INSERT OR IGNORE INTO ignored_message_ids (choice_id, message_id)
                         SELECT ?1, ?3 UNION
                         SELECT ?1, m.message_id FROM message_refs mr
                         JOIN messages m ON m.id = mr.message_id
                         WHERE mr.ref_message_id = ?3 AND m.account_id = ?2
                           AND m.is_draft = 0 AND m.message_id <> ''",
                        params![choice, account_id, own],
                    )?;
                    done.choices.push(choice);
                }
                tx.commit()?;
                Ok(done)
            })
            .await
    }

    /// Ignores what answers the message no longer.
    pub async fn stop_ignoring_replies(&self, message_id: i64) -> Result<()> {
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM ignored_mail WHERE (account_id, replies_to) IN
                       (SELECT account_id, message_id FROM messages WHERE id = ?1)",
                    [message_id],
                )?;
                Ok(())
            })
            .await
    }

    /// Takes back what a command to ignore mail did.
    pub async fn undo_ignore(&self, done: Ignoring) -> Result<()> {
        let threads = self
            .db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let mut changed = HashSet::new();
                for choice in done.choices {
                    changed.extend(stop(&tx, choice)?);
                }
                for message_id in done.followed {
                    tx.execute(
                        "UPDATE mute_keywords SET followed = 1 WHERE message_id = ?1",
                        [message_id],
                    )?;
                    tell_server(&tx, message_id, FOLLOWED, true)?;
                }
                tx.commit()?;
                Ok(changed)
            })
            .await?;
        self.ignored_changed(threads.into_iter().collect()).await;
        Ok(())
    }

    async fn ignored_changed(&self, thread_ids: Vec<i64>) {
        self.nudge(None, || SyncCmd::RunActions).await;
        self.bus.emit(CoreEvent::MailUpdated { thread_ids });
    }
}

fn nameless() -> CoreError {
    CoreError::Other("the message has no Message-ID".into())
}

fn ids(conn: &Connection, query: &str, params: impl rusqlite::Params) -> Result<Vec<i64>> {
    Ok(conn
        .prepare_cached(query)?
        .query_map(params, |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// The choices that ignore the conversation, those that rest too.
fn choices_of(conn: &Connection, thread_id: i64) -> Result<Vec<i64>> {
    ids(
        conn,
        &format!(
            "SELECT DISTINCT c.id FROM {BELONGS} WHERE m.thread_id = ?1 AND c.replies_to IS NULL"
        ),
        [thread_id],
    )
}

/// The conversations here with mail of the choice.
fn threads_of(conn: &Connection, choice: i64) -> Result<Vec<i64>> {
    ids(
        conn,
        &format!(
            "SELECT DISTINCT m.thread_id FROM {BELONGS}
             WHERE c.id = ?1 AND m.thread_id IS NOT NULL"
        ),
        [choice],
    )
}

fn add_thread(conn: &Connection, choice: i64, thread_id: i64) -> Result<usize> {
    Ok(conn
        .prepare_cached(
            "INSERT OR IGNORE INTO ignored_message_ids (choice_id, message_id)
             SELECT ?1, message_id FROM messages
             WHERE thread_id = ?2 AND is_draft = 0 AND message_id <> ''",
        )?
        .execute(params![choice, thread_id])?)
}

/// Starts to ignore the conversation, unless a choice does already or none of
/// its mail has a Message-ID to know it by. Returns the new choice.
fn choose(conn: &Connection, thread_id: i64) -> Result<Option<i64>> {
    let existing = choices_of(conn, thread_id)?;
    for &choice in &existing {
        add_thread(conn, choice, thread_id)?;
    }
    if !existing.is_empty() {
        return Ok(None);
    }
    let chosen = conn.execute(
        "INSERT INTO ignored_mail (account_id)
         SELECT account_id FROM messages
         WHERE thread_id = ?1 AND is_draft = 0 AND message_id <> '' LIMIT 1",
        [thread_id],
    )?;
    if chosen == 0 {
        return Ok(None);
    }
    let choice = conn.last_insert_rowid();
    add_thread(conn, choice, thread_id)?;
    Ok(Some(choice))
}

/// Ignores the conversation, and has the server know. Returns whether there
/// is anything to know it by.
pub(crate) fn ignore_thread(tx: &Transaction, thread_id: i64, done: &mut Ignoring) -> Result<bool> {
    done.choices.extend(choose(tx, thread_id)?);
    let choices = choices_of(tx, thread_id)?;
    if choices.is_empty() {
        return Ok(false);
    }
    let mut threads = HashSet::from([thread_id]);
    for choice in choices {
        threads.extend(threads_of(tx, choice)?);
    }
    for thread_id in threads {
        let followed = ids(
            tx,
            "UPDATE mute_keywords SET followed = 0
             WHERE followed AND message_id IN (SELECT id FROM messages WHERE thread_id = ?1)
             RETURNING message_id",
            [thread_id],
        )?;
        for &message_id in &followed {
            tell_server(tx, message_id, FOLLOWED, false)?;
        }
        done.followed.extend(followed);
        tell_server_of_thread(tx, thread_id, true)?;
    }
    Ok(true)
}

/// Ends the choice, and takes `$muted` off all its mail here, as RFC 9979
/// section 7.6 asks. Returns its conversations.
fn stop(tx: &Transaction, choice: i64) -> Result<Vec<i64>> {
    let conversation: Option<bool> = tx
        .query_row(
            "SELECT replies_to IS NULL FROM ignored_mail WHERE id = ?1",
            [choice],
            |row| row.get(0),
        )
        .optional()?;
    let threads = threads_of(tx, choice)?;
    if conversation == Some(true) {
        for &thread_id in &threads {
            tell_server_of_thread(tx, thread_id, false)?;
        }
    }
    tx.execute("DELETE FROM ignored_mail WHERE id = ?1", [choice])?;
    Ok(threads)
}

fn tell_server_of_thread(tx: &Transaction, thread_id: i64, muted: bool) -> Result<()> {
    let messages = ids(
        tx,
        "SELECT id FROM messages WHERE thread_id = ?1",
        [thread_id],
    )?;
    for message_id in messages {
        tell_server(tx, message_id, MUTED, muted)?;
    }
    Ok(())
}

/// Queues a change to a keyword of the message, where the account's server
/// has keywords and others don't share them. The user isn't told if it
/// fails, as the choice holds here all the same.
fn tell_server(tx: &Transaction, message_id: i64, keyword: &str, set: bool) -> Result<()> {
    let place: Option<(i64, Option<i64>)> = tx
        .prepare_cached(&format!(
            "SELECT m.account_id, m.thread_id FROM messages m
             JOIN accounts a ON a.id = m.account_id
             WHERE m.id = ?1 AND m.is_draft = 0 AND NOT {IS_SHARED}
               AND (a.mail_protocol = 'imap' OR (a.mail_protocol = 'jmap' AND m.jmap_id IS NOT NULL))"
        ))?
        .query_row([message_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((account_id, thread_id)) = place else {
        return Ok(());
    };
    if !repo::rights::can_set_keywords(tx, message_id)? {
        return Ok(());
    }
    let action = repo::actions::enqueue(
        tx,
        account_id,
        if set { "set_keyword" } else { "clear_keyword" },
        Some(message_id),
        thread_id,
        &serde_json::json!({ "keyword": keyword }),
        None,
    )?;
    repo::actions::note_automatic(tx, &[action])
}

/// Whether a message of the conversation has `$muted` on the server, or will.
fn is_muted_there(conn: &Connection, thread_id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM messages m
                JOIN mute_keywords k ON k.message_id = m.id
                JOIN accounts a ON a.id = m.account_id
                LEFT JOIN folders f ON f.id = m.folder_id
                WHERE m.thread_id = ?1 AND k.muted AND k.place = {PLACE})
             OR EXISTS (SELECT 1 FROM messages m
                JOIN pending_actions p ON p.message_id = m.id
                WHERE m.thread_id = ?1 AND p.kind = 'set_keyword'
                  AND p.state IN ('pending', 'inflight')
                  AND json_extract(p.payload, '$.keyword') = ?2)"
        ))?
        .query_row(params![thread_id, MUTED], |row| row.get(0))?)
}

/// Notes the keywords the server has on a message now, unless a change made
/// here is still on its way. `$muted` that is new there ignores the
/// conversation here, and the last one of it that somebody took off ends
/// that. Whatever else can lose a keyword doesn't: a message that is gone,
/// or that the server calls something else since, as after a move or a new
/// UIDVALIDITY. Neither does a sync that started over (`may_end`). Returns
/// whether what is ignored may have changed.
///
/// Ending a choice clears `$muted` only from the mail that is here. Older mail
/// that still has it and is only found later, as in a first sync, ignores the
/// conversation again.
pub(crate) fn note_keywords(
    conn: &Connection,
    message_id: i64,
    keywords: &[String],
    may_end: bool,
) -> Result<bool> {
    let has = |name: &str| keywords.iter().any(|k| k.eq_ignore_ascii_case(name));
    let (muted, followed) = (has(MUTED), has(FOLLOWED));
    let before: Option<(bool, bool, String)> = conn
        .prepare_cached("SELECT muted, followed, place FROM mute_keywords WHERE message_id = ?1")?
        .query_row([message_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    if before.is_none() && !muted && !followed {
        return Ok(false);
    }
    let now: Option<(Option<i64>, Option<String>)> = conn
        .prepare_cached(&format!(
            "SELECT m.thread_id, {PLACE} FROM messages m
             JOIN accounts a ON a.id = m.account_id
             LEFT JOIN folders f ON f.id = m.folder_id
             WHERE m.id = ?1 AND NOT {IS_SHARED}"
        ))?
        .query_row([message_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let Some((Some(thread_id), Some(place))) = now else {
        return Ok(false);
    };
    if muted || followed {
        conn.prepare_cached(
            "INSERT OR REPLACE INTO mute_keywords (message_id, muted, followed, place)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![message_id, muted, followed, place])?;
    } else {
        conn.prepare_cached("DELETE FROM mute_keywords WHERE message_id = ?1")?
            .execute([message_id])?;
    }
    let was_followed = before.as_ref().is_some_and(|(_, followed, _)| *followed);
    let was_muted = before.is_some_and(|(muted, _, there)| muted && there == place);
    let mut changed = was_followed != followed;
    if muted && !was_muted {
        changed |= choose(conn, thread_id)?.is_some();
    } else if was_muted && !muted && may_end && !is_muted_there(conn, thread_id)? {
        for choice in choices_of(conn, thread_id)? {
            end_there(conn, choice, thread_id)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Ends the choice as somebody took `$muted` off the conversation. One that a
/// new subject started from it is a conversation of its own on the server,
/// so while that has the keyword the choice goes on there.
fn end_there(conn: &Connection, choice: i64, thread_id: i64) -> Result<()> {
    let mut goes_on = false;
    for other in threads_of(conn, choice)? {
        goes_on |= other != thread_id && is_muted_there(conn, other)?;
    }
    if goes_on {
        conn.execute(
            "DELETE FROM ignored_message_ids WHERE choice_id = ?1 AND message_id IN
               (SELECT message_id FROM messages WHERE thread_id = ?2)",
            [choice, thread_id],
        )?;
    } else {
        conn.execute("DELETE FROM ignored_mail WHERE id = ?1", [choice])?;
    }
    Ok(())
}

/// Has mail of an ignored conversation that sync finds later, as older mail
/// is, belong to the choice.
pub(crate) fn found(conn: &Connection, message_id: i64) -> Result<()> {
    conn.prepare_cached(
        "INSERT OR IGNORE INTO ignored_message_ids (choice_id, message_id)
         SELECT c.id, found.message_id FROM messages found
         JOIN ignored_mail c ON c.account_id = found.account_id AND c.replies_to IS NULL
         WHERE found.id = ?1 AND found.is_draft = 0 AND found.message_id <> ''
           AND EXISTS (SELECT 1 FROM messages m JOIN ignored_message_ids i
                       ON i.choice_id = c.id AND i.message_id = m.message_id
                       WHERE m.thread_id = found.thread_id)",
    )?
    .execute([message_id])?;
    Ok(())
}

/// Whether the user ignores the message that just arrived with `keywords`: its
/// conversation, or a message that it answers, directly or further down. Then
/// it counts for what comes next, and is marked read where it may be. One that
/// was here before stays unread, unless a copy of it here is read, and so does
/// mail that others share. So does one that has `$muted` itself: it was there
/// when somebody ignored the conversation in another program or on another
/// device (RFC 9979 section 7.6).
pub(crate) fn arrived(tx: &Transaction, message_id: i64, keywords: &[String]) -> Result<bool> {
    let was_here: bool = tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM ignored_message_ids i
                            JOIN ignored_mail c ON c.id = i.choice_id
                            WHERE i.message_id = m.message_id AND c.account_id = m.account_id)
                AND NOT EXISTS (SELECT 1 FROM messages copy
                                WHERE copy.account_id = m.account_id
                                  AND copy.message_id = m.message_id
                                  AND copy.id <> m.id AND copy.is_read)
             FROM messages m WHERE m.id = ?1",
        )?
        .query_row([message_id], |row| row.get(0))?;
    let stays_unread = was_here || keywords.iter().any(|k| k.eq_ignore_ascii_case(MUTED));
    note_keywords(tx, message_id, keywords, true)?;
    struct New {
        thread_id: i64,
        name: Option<String>,
        outgoing: bool,
        shared: bool,
    }
    let new = tx
        .prepare_cached(&format!(
            "SELECT m.thread_id, NULLIF(m.message_id, ''), m.is_outgoing, {IS_SHARED}
             FROM messages m JOIN accounts a ON a.id = m.account_id
             WHERE m.id = ?1 AND m.thread_id IS NOT NULL AND m.is_draft = 0
               AND EXISTS (SELECT 1 FROM ignored_mail c WHERE c.account_id = a.id)"
        ))?
        .query_row([message_id], |row| {
            Ok(New {
                thread_id: row.get(0)?,
                name: row.get(1)?,
                outgoing: row.get(2)?,
                shared: row.get(3)?,
            })
        })
        .optional()?;
    let Some(new) = new else {
        return Ok(false);
    };
    // A message can answer an ignored conversation and yet be in another one,
    // which has mail of its own. Then it alone is ignored, not that one. After
    // the ignored one was deleted for good, replies stored in the wrong order
    // can look like that too.
    let choices = tx
        .prepare_cached(&format!(
            "SELECT c.id, c.replies_to IS NULL,
                    c.replies_to IS NOT NULL
                    OR EXISTS (SELECT 1 FROM messages m JOIN ignored_message_ids i
                               ON i.choice_id = c.id AND i.message_id = m.message_id
                               WHERE m.thread_id = ?2)
                    OR NOT EXISTS (SELECT 1 FROM messages other
                                   WHERE other.thread_id = ?2 AND other.id <> ?1
                                     AND other.is_draft = 0)
             FROM ignored_mail c
             WHERE c.id IN (
                 SELECT i.choice_id FROM message_refs mr
                 JOIN ignored_message_ids i ON i.message_id = mr.ref_message_id
                 WHERE mr.message_id = ?1
                 UNION SELECT choice_id FROM ignored_message_ids WHERE message_id = ?3
                 UNION SELECT c.id FROM {BELONGS}
                 WHERE m.thread_id = ?2 AND c.replies_to IS NULL)
               AND c.account_id = (SELECT account_id FROM messages WHERE id = ?1)
               AND (c.replies_to IS NULL OR c.replies_to IS NOT ?3)
               AND (c.replies_to IS NOT NULL
                    OR (c.id NOT IN {RESTING}
                        AND NOT EXISTS (SELECT 1 FROM messages m
                                        JOIN mute_keywords k ON k.message_id = m.id
                                        WHERE m.thread_id = ?2 AND k.followed)))"
        ))?
        .query_map(params![message_id, new.thread_id, new.name], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<(i64, bool, bool)>>>()?;
    if choices.is_empty() {
        return Ok(false);
    }
    let joined = || choices.iter().filter(|&&(.., joins)| joins);
    let ignores_conversation = joined().any(|&(_, conversation, _)| conversation);
    for &(choice, ..) in joined() {
        tx.prepare_cached(
            "INSERT OR IGNORE INTO ignored_message_ids (choice_id, message_id)
             SELECT ?1, ?2 WHERE ?2 IS NOT NULL",
        )?
        .execute(params![choice, new.name])?;
    }
    if new.outgoing {
        return Ok(false);
    }
    if ignores_conversation && !is_muted_there(tx, new.thread_id)? {
        tell_server(tx, message_id, MUTED, true)?;
    }
    if !stays_unread && !new.shared {
        crate::rules::apply_quietly(tx, new.thread_id, message_id, &RuleAction::MarkRead)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::testutil,
        rules::{Arrival, Sorter},
    };

    /// A mailbox with two messages in one conversation, the second of them a
    /// reply to the first.
    fn mailbox() -> Connection {
        let conn = testutil::conn();
        testutil::seed_account(&conn);
        let (thread_id, first) = testutil::seed_message(&conn, "ana@example.com", "Plans", false);
        let (_, reply) = testutil::seed_message(&conn, "sam@example.com", "Re: Plans", false);
        assert_eq!((thread_id, first, reply), (1, 1, 2));
        conn.execute_batch(
            "UPDATE messages SET thread_id = 1;
             INSERT INTO message_refs (message_id, ref_message_id) VALUES (2, 'mid-1');",
        )
        .unwrap();
        conn
    }

    /// Mail that answers `answered`, in conversation `thread_id` or in one of
    /// its own.
    fn answer(conn: &Connection, answered: &str, thread_id: Option<i64>) -> i64 {
        let (_, message_id) = testutil::seed_message(conn, "sam@example.com", "News", false);
        conn.execute(
            "INSERT INTO message_refs (message_id, ref_message_id) VALUES (?1, ?2)",
            params![message_id, answered],
        )
        .unwrap();
        if let Some(thread_id) = thread_id {
            conn.execute(
                "UPDATE messages SET thread_id = ?2 WHERE id = ?1",
                [message_id, thread_id],
            )
            .unwrap();
        }
        message_id
    }

    /// The conversations stay, as the names of the next messages count them.
    fn delete_all(conn: &Connection) {
        conn.execute("DELETE FROM messages", []).unwrap();
    }

    fn ignore(conn: &mut Connection, thread_id: i64) -> Ignoring {
        let tx = conn.transaction().unwrap();
        let mut done = Ignoring::default();
        assert!(ignore_thread(&tx, thread_id, &mut done).unwrap());
        tx.commit().unwrap();
        done
    }

    /// Whether `message_id` arrives without a notification, and whether it is
    /// read then.
    fn arrives(conn: &mut Connection, message_id: i64) -> (bool, bool) {
        arrives_with(conn, message_id, &[])
    }

    fn arrives_with(conn: &mut Connection, message_id: i64, keywords: &[&str]) -> (bool, bool) {
        let arrival = Arrival {
            keywords: keywords.iter().map(|k| (*k).to_owned()).collect(),
            ..Arrival::default()
        };
        let tx = conn.transaction().unwrap();
        let sorted = Sorter::load(&tx, 1)
            .unwrap()
            .arrived(&tx, message_id, arrival)
            .unwrap();
        tx.commit().unwrap();
        let read = conn
            .query_row(
                "SELECT is_read FROM messages WHERE id = ?1",
                [message_id],
                |row| row.get(0),
            )
            .unwrap();
        (sorted.silent(), read)
    }

    const QUIET: (bool, bool) = (true, true);
    const QUIET_UNREAD: (bool, bool) = (true, false);
    const NEW: (bool, bool) = (false, false);

    fn is_ignored(conn: &Connection, thread_id: i64) -> bool {
        !choices_of(conn, thread_id).unwrap().is_empty()
    }

    fn said(conn: &Connection, message_id: i64, keywords: &[&str], may_end: bool) -> bool {
        let keywords = keywords.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>();
        note_keywords(conn, message_id, &keywords, may_end).unwrap()
    }

    /// The keyword changes that wait, as message, keyword and whether it is
    /// set, and forgets them as done.
    fn told(conn: &Connection) -> Vec<(i64, String, bool)> {
        let told = conn
            .prepare(
                "SELECT message_id, json_extract(payload, '$.keyword'), kind = 'set_keyword'
                 FROM pending_actions WHERE kind IN ('set_keyword', 'clear_keyword') ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        conn.execute("DELETE FROM pending_actions", []).unwrap();
        told
    }

    #[test]
    fn mail_in_an_ignored_conversation_arrives_read() {
        let mut conn = mailbox();
        assert_eq!(arrives(&mut conn, 2), NEW);
        ignore(&mut conn, 1);
        let next = answer(&conn, "elsewhere", Some(1));
        assert_eq!(arrives(&mut conn, next), QUIET);
        // So does one without a Message-ID.
        let nameless = answer(&conn, "mid-1", Some(1));
        conn.execute(
            "UPDATE messages SET message_id = NULL WHERE id = ?1",
            [nameless],
        )
        .unwrap();
        assert_eq!(arrives(&mut conn, nameless), QUIET);
        // What was there before stays unread.
        let unread = "SELECT COUNT(*) FROM messages WHERE is_read = 0";
        let unread: i64 = conn.query_row(unread, [], |row| row.get(0)).unwrap();
        assert_eq!(unread, 2);
    }

    #[test]
    fn a_reply_is_ignored_after_its_conversation_was_deleted_for_good() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        delete_all(&conn);
        let reply = answer(&conn, "mid-2", None);
        assert_eq!(arrives(&mut conn, reply), QUIET);
        // It counts for the next one, though that names nothing older.
        let name: String = conn
            .query_row(
                "SELECT message_id FROM messages WHERE id = ?1",
                [reply],
                |row| row.get(0),
            )
            .unwrap();
        delete_all(&conn);
        let next = answer(&conn, &name, None);
        assert_eq!(arrives(&mut conn, next), QUIET);
        let other = answer(&conn, "unrelated", None);
        assert_eq!(arrives(&mut conn, other), NEW);
    }

    #[test]
    fn a_reply_with_a_new_subject_belongs_to_the_choice() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        let renamed = answer(&conn, "mid-1", None);
        let own: i64 = conn
            .query_row(
                "SELECT thread_id FROM messages WHERE id = ?1",
                [renamed],
                |row| row.get(0),
            )
            .unwrap();
        assert_ne!(own, 1);
        assert_eq!(arrives(&mut conn, renamed), QUIET);
        assert!(is_ignored(&conn, own));

        // To stop there stops it for both.
        let tx = conn.transaction().unwrap();
        for choice in choices_of(&tx, own).unwrap() {
            let mut threads = stop(&tx, choice).unwrap();
            threads.sort();
            assert_eq!(threads, [1, own]);
        }
        tx.commit().unwrap();
        assert!(!is_ignored(&conn, 1) && !is_ignored(&conn, own));
    }

    #[tokio::test]
    async fn only_the_replies_to_a_message_are_ignored_with_it() {
        let folder = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(folder.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                testutil::seed_message(conn, "ana@example.com", "Plans", false);
                testutil::seed_message(conn, "sam@example.com", "Plans", false);
                conn.execute("UPDATE messages SET thread_id = 1", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let done = core.ignore_replies(2).await.unwrap();
        // Once more changes nothing, so there is nothing to undo.
        assert_eq!(core.ignore_replies(2).await.unwrap(), Ignoring::default());
        let ignored = core.ignored_mail().await.unwrap();
        assert_eq!(ignored.replies, HashSet::from([2]));
        assert!(ignored.threads.is_empty());
        core.db
            .write(|conn| {
                let other = answer(conn, "mid-1", Some(1));
                assert_eq!(arrives(conn, other), NEW);
                let reply = answer(conn, "mid-2", Some(1));
                assert_eq!(arrives(conn, reply), QUIET);
                // The message itself comes back, as after a move elsewhere.
                assert_eq!(arrives(conn, 2), NEW);
                delete_all(conn);
                let late = answer(conn, "mid-2", None);
                assert_eq!(arrives(conn, late), QUIET);
                // The server has no keyword for a part of a conversation.
                assert!(told(conn).is_empty());
                Ok(())
            })
            .await
            .unwrap();
        core.undo_ignore(done).await.unwrap();
        core.db
            .write(|conn| {
                let late = answer(conn, "mid-2", None);
                assert_eq!(arrives(conn, late), NEW);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[test]
    fn mail_that_others_share_or_that_cant_be_marked_is_quiet_and_stays_unread() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        conn.execute("UPDATE folders SET can_mark_read = 0", [])
            .unwrap();
        let next = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, next), QUIET_UNREAD);

        let mut conn = mailbox();
        testutil::share_account(&conn, 1);
        ignore(&mut conn, 1);
        let next = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, next), QUIET_UNREAD);
        // Nor does anybody else hear of the choice, or make it.
        assert!(told(&conn).is_empty());
        let (other, message) = testutil::seed_message(&conn, "ana@example.com", "Other", false);
        assert!(!said(&conn, message, &[MUTED], true));
        assert!(!is_ignored(&conn, other));
    }

    #[test]
    fn mail_seen_again_keeps_whether_it_is_read() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        assert_eq!(arrives(&mut conn, 2), QUIET_UNREAD);
        // As after a move that keeps its keywords.
        assert_eq!(arrives_with(&mut conn, 2, &[MUTED]), QUIET_UNREAD);
    }

    #[test]
    fn a_second_copy_is_read_as_the_first_one_is() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        let first = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, first), QUIET);
        // Once from the sender and once through a list.
        let second = answer(&conn, "mid-1", Some(1));
        conn.execute(
            "UPDATE messages SET message_id = 'mid-' || ?1 WHERE id = ?2",
            [first, second],
        )
        .unwrap();
        assert_eq!(arrives(&mut conn, second), QUIET);
    }

    #[test]
    fn mail_that_is_muted_when_it_arrives_is_quiet_and_stays_unread() {
        let mut conn = mailbox();
        let next = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives_with(&mut conn, next, &[MUTED]), QUIET_UNREAD);
        assert!(is_ignored(&conn, 1));
        // The server has it from there.
        assert!(told(&conn).is_empty());
        let later = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives_with(&mut conn, later, &["$Muted"]), QUIET_UNREAD);
        // What comes after it is new.
        let last = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, last), QUIET);
        let followed = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives_with(&mut conn, followed, &[MUTED, FOLLOWED]), NEW);
    }

    /// It names an ignored message, but answers mail of another conversation.
    #[test]
    fn a_message_that_joins_two_conversations_ignores_only_itself() {
        let mut conn = mailbox();
        let (other, _) = testutil::seed_message(&conn, "kim@example.com", "Lunch", false);
        ignore(&mut conn, 1);
        told(&conn);
        let both = answer(&conn, "mid-1", Some(other));
        assert_eq!(arrives(&mut conn, both), QUIET);
        assert!(!is_ignored(&conn, other));
        assert!(told(&conn).is_empty());
        let next = answer(&conn, &format!("mid-{both}"), Some(other));
        assert_eq!(arrives(&mut conn, next), NEW);

        // Not even that where the user follows the other one.
        said(&conn, next, &[FOLLOWED], true);
        let both = answer(&conn, "mid-1", Some(other));
        assert_eq!(arrives(&mut conn, both), NEW);
    }

    #[test]
    fn what_is_ignored_is_found_without_reading_all_mail() {
        let conn = mailbox();
        let analyzed = "SELECT COUNT(*) FROM sqlite_schema WHERE name = 'sqlite_stat1'";
        let analyzed: i64 = conn.query_row(analyzed, [], |row| row.get(0)).unwrap();
        assert_eq!(analyzed, 0);
        for query in [ignored_threads(), ANSWERED.to_owned()] {
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            // The choices and the followed messages are few.
            let whole = |step: &&String| step.starts_with("SCAN") || step.contains("AUTOMATIC");
            for step in plan.iter().filter(whole) {
                let table = step.split(' ').nth(1);
                assert!(matches!(table, Some("c" | "k")), "{plan:#?}");
            }
            // Nor is all mail of an account.
            let mut mail = plan.iter().filter(|step| step.starts_with("SEARCH m "));
            let few = |step: &String| step.contains("message_id=?") || step.contains("thread_id=?");
            assert!(mail.all(few), "{plan:#?}");
        }
    }

    #[test]
    fn a_reply_the_user_sends_counts_for_the_answers_to_it() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        let sent = answer(&conn, "mid-1", None);
        conn.execute("UPDATE messages SET is_outgoing = 1 WHERE id = ?1", [sent])
            .unwrap();
        assert!(!arrives(&mut conn, sent).0);
        let name = format!("mid-{sent}");
        delete_all(&conn);
        let next = answer(&conn, &name, None);
        assert_eq!(arrives(&mut conn, next), QUIET);
    }

    #[test]
    fn the_server_hears_of_a_choice_and_of_its_end() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        let muted = |id| (id, MUTED.to_owned(), true);
        assert_eq!(told(&conn), [muted(1), muted(2)]);
        assert!(!said(&conn, 1, &["$Muted"], true));

        // One message that has it is enough.
        let next = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, next), QUIET);
        assert!(told(&conn).is_empty());
        let renamed = answer(&conn, "mid-1", None);
        assert_eq!(arrives(&mut conn, renamed), QUIET);
        assert_eq!(told(&conn), [muted(renamed)]);

        // It goes off every one (RFC 9979 section 7.6).
        let tx = conn.transaction().unwrap();
        for choice in choices_of(&tx, 1).unwrap() {
            stop(&tx, choice).unwrap();
        }
        tx.commit().unwrap();
        let mut told = told(&conn);
        told.sort();
        assert_eq!(
            told,
            [1, 2, next, renamed].map(|id| (id, MUTED.to_owned(), false))
        );
        // The server says so later, which is no news.
        assert!(!said(&conn, 1, &["$muted"], true));
        assert!(!is_ignored(&conn, 1));

        for protocol in ["gmail", "exchange", "pop3"] {
            let mut conn = mailbox();
            conn.execute(
                "UPDATE accounts SET mail_protocol = ?1,
                     provider = iif(?1 = 'gmail', 'gmail', 'generic'),
                     ews_url = iif(?1 = 'exchange', 'https://mail.example.com/', '')",
                [protocol],
            )
            .unwrap();
            ignore(&mut conn, 1);
            assert!(self::told(&conn).is_empty(), "{protocol}");
        }
    }

    #[test]
    fn another_program_can_ignore_a_conversation_and_end_it() {
        let mut conn = mailbox();
        assert!(said(&conn, 1, &["$Muted"], true));
        said(&conn, 2, &[MUTED], true);
        assert!(is_ignored(&conn, 1));
        // It ends with the last one.
        assert!(!said(&conn, 1, &[], true));
        assert!(is_ignored(&conn, 1));
        assert!(said(&conn, 2, &[], true));
        assert!(!is_ignored(&conn, 1));

        // Under another subject, it is a conversation of its own there.
        assert!(said(&conn, 1, &[MUTED], true));
        let renamed = answer(&conn, "mid-1", None);
        assert_eq!(arrives(&mut conn, renamed), QUIET);
        said(&conn, renamed, &[MUTED], true);
        assert!(said(&conn, 1, &[], true));
        assert!(!is_ignored(&conn, 1));
        let own = "SELECT thread_id FROM messages WHERE id = ?1";
        let own = conn.query_row(own, [renamed], |row| row.get(0)).unwrap();
        assert!(is_ignored(&conn, own));
    }

    #[test]
    fn a_keyword_that_got_lost_ends_nothing() {
        // (what happened, whether it could be somebody's wish)
        let cases = [
            ("DELETE FROM messages WHERE id = 1", true),
            // Another program moved it, or the folder was numbered anew.
            ("UPDATE messages SET uid = 90 WHERE id = 1", true),
            ("UPDATE folders SET uidvalidity = 90", true),
            ("SELECT 1 WHERE 0", false),
        ];
        for (sql, may_end) in cases {
            let conn = mailbox();
            assert!(said(&conn, 1, &[MUTED], true));
            conn.execute(sql, []).unwrap();
            for message_id in [1, 2] {
                said(&conn, message_id, &[], may_end);
                said(&conn, message_id, &[], true);
            }
            assert!(is_ignored(&conn, 1), "{sql}");
        }
        // A server that never had it can't take it off either.
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        told(&conn);
        assert!(!said(&conn, 1, &[], true));
        assert!(is_ignored(&conn, 1));
    }

    #[test]
    fn followed_wins_while_it_is_there() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        told(&conn);
        assert!(said(&conn, 2, &[MUTED, FOLLOWED], true));
        let next = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, next), NEW);
        let renamed = answer(&conn, "mid-1", None);
        assert_eq!(arrives(&mut conn, renamed), NEW);
        assert!(said(&conn, 2, &[MUTED], true));
        let later = answer(&conn, "mid-1", Some(1));
        assert_eq!(arrives(&mut conn, later), QUIET);
    }

    #[tokio::test]
    async fn followed_in_one_account_changes_nothing_in_another() {
        let folder = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(folder.path()))
            .await
            .unwrap();
        // The same list comes to both.
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                testutil::seed_message(conn, "ana@example.com", "Plans", false);
                testutil::seed_message(conn, "ana@example.com", "Plans", false);
                conn.execute_batch(
                    "INSERT INTO accounts (id, email, provider, auth_kind, username,
                         incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                         mail_protocol, settings_json)
                     SELECT 2, 'sam@example.org', provider, auth_kind, username,
                         incoming_host, incoming_port, smtp_host, smtp_port, created_at,
                         mail_protocol, settings_json FROM accounts;
                     INSERT INTO folders (id, account_id, path, role)
                     VALUES (2, 2, 'INBOX', 'inbox');
                     UPDATE threads SET account_id = 2 WHERE id = 2;
                     UPDATE messages SET account_id = 2, folder_id = 2, message_id = 'mid-1'
                     WHERE id = 2;",
                )?;
                note_keywords(conn, 2, &[FOLLOWED.to_owned()], true)?;
                Ok(())
            })
            .await
            .unwrap();
        core.ignore_threads(vec![1]).await.unwrap();
        let ignored = core.ignored_mail().await.unwrap();
        assert_eq!(ignored.threads, HashSet::from([1]));
        core.db
            .write(|conn| {
                let next = answer(conn, "mid-1", Some(1));
                assert_eq!(arrives(conn, next), QUIET);
                Ok(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn several_conversations_are_ignored_and_taken_back_at_once() {
        let folder = tempfile::tempdir().unwrap();
        let core = Core::start_mail_ui(crate::config::Paths::for_tests(folder.path()))
            .await
            .unwrap();
        core.db
            .write(|conn| {
                testutil::seed_account(conn);
                for subject in ["Plans", "Lunch", "Trip", "Nameless"] {
                    testutil::seed_message(conn, "ana@example.com", subject, false);
                }
                conn.execute("UPDATE messages SET message_id = NULL WHERE id = 4", [])?;
                note_keywords(conn, 3, &[FOLLOWED.to_owned()], true)?;
                Ok(())
            })
            .await
            .unwrap();
        let ignored = || async { core.ignored_mail().await.unwrap().threads };

        core.ignore_threads(vec![1]).await.unwrap();
        // Nothing would know the last one's replies.
        let done = core.ignore_threads(vec![1, 2, 3, 4]).await.unwrap();
        assert_eq!(done.conversations, 3);
        assert_eq!(ignored().await, HashSet::from([1, 2, 3]));
        assert!(core.ignore_threads(vec![4]).await.is_err());

        // What was ignored before stays, and what was followed is again.
        core.undo_ignore(done).await.unwrap();
        assert_eq!(ignored().await, HashSet::from([1]));
        let followed = core.db.read(|conn| {
            Ok(conn.query_row(
                "SELECT k.followed, p.kind FROM mute_keywords k
                 JOIN pending_actions p ON p.message_id = k.message_id
                 WHERE k.message_id = 3 AND json_extract(p.payload, '$.keyword') = '$followed'
                 ORDER BY p.id DESC LIMIT 1",
                [],
                |row| Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?)),
            )?)
        });
        assert_eq!(followed.await.unwrap(), (true, "set_keyword".to_owned()));

        core.stop_ignoring_threads(vec![1, 2]).await.unwrap();
        assert!(ignored().await.is_empty());
    }

    #[test]
    fn the_choices_go_with_their_account() {
        let mut conn = mailbox();
        ignore(&mut conn, 1);
        conn.execute("DELETE FROM accounts", []).unwrap();
        for table in ["ignored_mail", "ignored_message_ids", "mute_keywords"] {
            let left: i64 = conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(left, 0, "{table}");
        }
    }
}
