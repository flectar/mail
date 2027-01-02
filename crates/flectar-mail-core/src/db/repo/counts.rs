//! Exact sidebar badges, sharing the predicate shapes of `threads::list`.
//! Kept out of threads.rs so the two evolve independently.

use super::folders::{id_list, with_ids};
use super::threads::{SCHEDULED_SEND, in_any, in_drafts, not_in_trash_or_spam, outside};
use crate::error::Result;
use crate::models::{MailGrouping, MailboxBadgeCounts, NonEmptyMailboxes, Settings, roles};
use rusqlite::Connection;
use rusqlite::types::ValueRef;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Every unread conversation's messages, one conversation after another
/// (`CROSS JOIN` keeps the conversations the outer loop), with the extra
/// Gmail label or JMAP mailbox folders each message is in. Its folders decide
/// which mailboxes and folders list the conversation, as in `threads::list`.
/// Only the index on a conversation's messages and folders is read, never the
/// messages. Which of them Starred lists comes from
/// [`starred_conversations_sql`].
const CONVERSATION_ROWS_SQL: &str = "
    SELECT t.id, t.account_id, t.routed_tab, s.thread_id IS NOT NULL,
           m.folder_id, mf.folder_id
    FROM threads t
    LEFT JOIN snoozes s ON s.thread_id = t.id
    CROSS JOIN messages m ON m.thread_id = t.id
    LEFT JOIN message_folders mf
           ON mf.message_id = m.id
          AND t.account_id IN (
                SELECT id FROM accounts WHERE provider = 'gmail' OR mail_protocol = 'jmap'
          )
    WHERE t.unread_count > 0";

/// The unread conversations Starred lists, as in `threads::list`: those with
/// a starred message outside Trash and Spam. Only the starred conversations
/// are read, through their index.
fn starred_conversations_sql() -> String {
    format!(
        "SELECT t.id FROM threads t INDEXED BY idx_threads_starred
         WHERE t.starred_count > 0 AND t.unread_count > 0
           AND EXISTS (SELECT 1 FROM messages m
                       WHERE m.thread_id = t.id AND m.is_starred = 1 AND {})",
        not_in_trash_or_spam()
    )
}

/// Every unread message, one after another, with its extra Gmail label or
/// JMAP mailbox folders. Snoozes and inbox tabs belong to the conversation,
/// as in `threads::list_messages`.
const MESSAGE_ROWS_SQL: &str = "
    SELECT m.id, m.account_id, t.routed_tab, s.thread_id IS NOT NULL, m.is_starred,
           m.folder_id, mf.folder_id, m.thread_id
    FROM messages m
    CROSS JOIN threads t ON t.id = m.thread_id
    LEFT JOIN snoozes s ON s.thread_id = m.thread_id
    LEFT JOIN message_folders mf
           ON mf.message_id = m.id
          AND m.account_id IN (
                SELECT id FROM accounts WHERE provider = 'gmail' OR mail_protocol = 'jmap'
          )
    WHERE m.is_read = 0 AND m.is_draft = 0 AND m.thread_id IS NOT NULL";

/// Unread conversations or messages per manual label. A conversation is
/// listed when a message outside Trash and Spam has the label. Categories
/// are inbox tabs and are counted with the inbox. The condition names the
/// label so that only the folders of mail that has one are looked up. The
/// order is fixed for conversations: with the statistics of a store that was
/// empty at the launch, SQLite read all labelled mail for each unread one. For
/// messages it may start from the labels, which is faster when few have one.
fn labels_sql(messages: bool) -> String {
    let (unread, counted) = if messages {
        (
            "messages m
             JOIN message_labels ml ON ml.message_id = m.id
             JOIN labels l ON l.id = ml.label_id AND l.is_auto = 0
             WHERE m.is_read = 0 AND m.is_draft = 0 AND m.thread_id IS NOT NULL",
            "m.id",
        )
    } else {
        (
            "threads t
             CROSS JOIN messages m ON m.thread_id = t.id
             CROSS JOIN message_labels ml ON ml.message_id = m.id
             CROSS JOIN labels l ON l.id = ml.label_id AND l.is_auto = 0
             WHERE t.unread_count > 0",
            "DISTINCT t.id",
        )
    };
    let account = if messages { "m" } else { "t" };
    format!(
        "SELECT {account}.account_id, ml.label_id, COUNT({counted})
         FROM {unread} AND CASE WHEN ml.label_id THEN {} END
         GROUP BY {account}.account_id, ml.label_id",
        not_in_trash_or_spam()
    )
}

/// Whether each conversation's newest incoming message is automated, which
/// puts a conversation without a route in Other rather than Important, as in
/// `threads::list`. Asked once, for the unrouted inbox mail of a refresh;
/// `?1` is a JSON array of conversation ids.
const NEWEST_INCOMING_SQL: &str = "
    SELECT c.value,
           (SELECT m.is_automated FROM messages m
            WHERE m.thread_id = c.value AND m.is_draft = 0 AND m.is_outgoing = 0
            ORDER BY m.date DESC, m.id DESC LIMIT 1)
    FROM json_each(?1) c";

/// Query-plan details for the pass over unread mail behind the badges.
pub fn badge_query_plan(conn: &Connection, grouping: MailGrouping) -> Result<Vec<String>> {
    let sql = match grouping {
        MailGrouping::Conversations => CONVERSATION_ROWS_SQL,
        MailGrouping::Messages => MESSAGE_ROWS_SQL,
    };
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    Ok(stmt
        .query_map([], |row| row.get(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Whether conversation `?1` has unread mail outside the folders `away`. This
/// and [`in_sent_sql`] run once for each conversation that needs them, so they
/// have the ids written in rather than the query for them.
fn unread_outside_sql(away: &[i64]) -> String {
    format!(
        "SELECT EXISTS (SELECT 1 FROM messages m INDEXED BY idx_messages_thread
         WHERE m.thread_id = ?1 AND m.is_read = 0 AND m.is_draft = 0 AND {})",
        outside(&id_list(away))
    )
}

/// Whether conversation `?1` has a message in the folders `sent` that isn't in
/// those in `away` as well.
fn in_sent_sql(sent: &[i64], away: &[i64]) -> String {
    format!(
        "SELECT EXISTS (SELECT 1 FROM messages m INDEXED BY idx_messages_thread
         WHERE m.thread_id = ?1 AND {} AND {})",
        in_any(&id_list(sent)),
        outside(&id_list(away))
    )
}

/// The standard mailboxes a folder's role lists its mail in. Drafts counts
/// every draft and Starred is a flag, so neither is a role here.
#[derive(Clone, Copy)]
enum Mailbox {
    Inbox,
    Sent,
    Archive,
    Spam,
    Trash,
}

/// The inbox tab that lists an inbox conversation, as `threads::list`
/// routes it.
#[derive(Clone, Copy, Default)]
enum Tab {
    /// Not routed yet: the newest incoming message decides.
    #[default]
    Unrouted,
    Important,
    Other,
    /// A category, by label id.
    Category(i64),
    /// A route nothing lists.
    Elsewhere,
}

impl Tab {
    fn routed(route: ValueRef<'_>) -> Self {
        match route {
            ValueRef::Null | ValueRef::Text(b"pending") => Self::Unrouted,
            ValueRef::Text(b"important") => Self::Important,
            ValueRef::Text(b"other") => Self::Other,
            ValueRef::Text(route) => {
                let id = |prefix: &[u8]| {
                    route
                        .strip_prefix(prefix)
                        .and_then(|id| std::str::from_utf8(id).ok()?.parse().ok())
                };
                id(b"label:").map(Self::Category).unwrap_or(Self::Elsewhere)
            }
            _ => Self::Elsewhere,
        }
    }
}

/// One unread conversation or message, gathered from its rows.
#[derive(Default)]
struct Item {
    id: i64,
    account_id: i64,
    tab: Tab,
    snoozed: bool,
    /// A conversation with a starred message outside Trash and Spam, or a
    /// starred message, which [`Tally::add`] keeps out of Starred when its
    /// own folders are Trash or Spam.
    starred: bool,
    folders: Vec<i64>,
    thread_id: i64,
}

impl Item {
    fn start(&mut self, id: i64, account_id: i64, tab: Tab) {
        self.id = id;
        self.account_id = account_id;
        self.tab = tab;
        self.folders.clear();
    }
}

/// The badges of every account, filled in one item at a time.
struct Tally<'db> {
    /// Items are messages rather than conversations.
    messages: bool,
    counts: Vec<MailboxBadgeCounts>,
    positions: HashMap<i64, usize>,
    /// The account of the previous item, since items come account by account.
    last_account: Option<(i64, usize)>,
    roles: HashMap<i64, Mailbox>,
    /// Those of them with a role of their own, unlike an Archive's folders by
    /// date, which also count by themselves.
    standard: HashSet<i64>,
    /// The folders inside Spam and Trash, which count as those where an
    /// account leaves them out.
    inside_away: HashSet<i64>,
    /// Only conversations spanning Spam or Trash and another folder need
    /// their individual read flags checked. Keep the main pass index-only.
    unread_outside: rusqlite::CachedStatement<'db>,
    /// The same for conversations spanning Spam or Trash and Sent, which
    /// lists those with a message of its own that isn't there as well.
    in_sent: rusqlite::CachedStatement<'db>,
    /// Per account: each folder's count and the mailbox its role lists it in.
    folders: Vec<HashMap<i64, (i64, Option<Mailbox>)>>,
    labels: Vec<HashMap<i64, i64>>,
    /// Unrouted inbox items, as (conversation, account index), waiting for
    /// `NEWEST_INCOMING_SQL` to tell Important from Other.
    unrouted: Vec<(i64, usize)>,
}

impl<'db> Tally<'db> {
    fn new(conn: &'db Connection, messages: bool) -> Result<Self> {
        let counts = conn
            .prepare("SELECT id FROM accounts ORDER BY sort_order, id")?
            .query_map([], |row| {
                Ok(MailboxBadgeCounts {
                    account_id: row.get(0)?,
                    ..Default::default()
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let positions = counts
            .iter()
            .enumerate()
            .map(|(index, counts)| (counts.account_id, index))
            .collect();
        let mut standard = HashSet::new();
        let roles = conn
            .prepare(&with_ids(
                conn,
                format!(
                    "SELECT id, COALESCE(role, 'archive'), role IS NOT NULL FROM folders
                     WHERE role IN ('inbox', 'sent', 'spam', 'trash') OR id IN {}",
                    super::folders::ARCHIVED
                ),
            )?)?
            .query_map([], |row| {
                let mailbox = match row.get_ref(1)?.as_str()? {
                    roles::INBOX => Mailbox::Inbox,
                    roles::SENT => Mailbox::Sent,
                    roles::ARCHIVE => Mailbox::Archive,
                    roles::SPAM => Mailbox::Spam,
                    _ => Mailbox::Trash,
                };
                let id = row.get(0)?;
                if row.get(2)? {
                    standard.insert(id);
                }
                Ok((id, mailbox))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let away = super::folders::ids_with_role(conn, &[roles::TRASH, roles::SPAM])?;
        let mut sent = roles
            .iter()
            .filter(|(_, mailbox)| matches!(mailbox, Mailbox::Sent))
            .map(|(id, _)| *id)
            .collect::<Vec<_>>();
        sent.sort_unstable();
        let unread_outside = conn.prepare_cached(&unread_outside_sql(&away))?;
        let in_sent = conn.prepare_cached(&in_sent_sql(&sent, &away))?;
        let inside_away = away
            .into_iter()
            .filter(|id| !roles.contains_key(id))
            .collect();
        Ok(Self {
            messages,
            folders: vec![HashMap::new(); counts.len()],
            labels: vec![HashMap::new(); counts.len()],
            counts,
            positions,
            last_account: None,
            roles,
            standard,
            inside_away,
            unread_outside,
            in_sent,
            unrouted: Vec::new(),
        })
    }

    /// Counts the item in each view that lists it.
    fn add(&mut self, item: &mut Item) -> Result<()> {
        let index = match self.last_account {
            Some((account_id, index)) if account_id == item.account_id => index,
            _ => {
                let Some(&index) = self.positions.get(&item.account_id) else {
                    return Ok(());
                };
                self.last_account = Some((item.account_id, index));
                index
            }
        };
        item.folders.sort_unstable();
        item.folders.dedup();
        let (mut inbox, mut sent, mut archive, mut spam, mut trash) =
            (false, false, false, false, false);
        let (mut inside_away, mut other_folder) = (false, false);
        let roles = &self.roles;
        for folder in &item.folders {
            let (count, mailbox) = self.folders[index]
                .entry(*folder)
                .or_insert_with(|| (0, roles.get(folder).copied()));
            *count += 1;
            match mailbox {
                Some(Mailbox::Inbox) => inbox = true,
                Some(Mailbox::Sent) => sent = true,
                Some(Mailbox::Archive) => archive = true,
                Some(Mailbox::Spam) => spam = true,
                Some(Mailbox::Trash) => trash = true,
                None if self.inside_away.contains(folder) => inside_away = true,
                None => other_folder = true,
            }
        }
        let away = spam || trash || inside_away;
        // Sent leaves out mail in Trash and Spam too.
        if sent && away {
            sent = !self.messages
                && self
                    .in_sent
                    .query_row([item.thread_id], |row| row.get::<_, bool>(0))?;
        }
        let counts = &mut self.counts[index];
        // Starred leaves out mail in Trash and Spam. A starred conversation
        // was checked message by message, a message is by its own folders.
        counts.starred += i64::from(item.starred && !(self.messages && away));
        // Archive leaves out what is also in the inbox.
        let archive = archive && !inbox;
        let inbox = inbox && !item.snoozed;
        counts.sent += i64::from(sent);
        counts.archive += i64::from(archive);
        counts.spam += i64::from(spam);
        counts.trash += i64::from(trash);

        // The rows of folders inside Spam and Trash go with those.
        if inside_away {
            for folder in &item.folders {
                if self.inside_away.contains(folder) {
                    *counts
                        .spam_trash_overlap
                        .folders
                        .entry(*folder)
                        .or_default() += 1;
                }
            }
        }

        // A read reply in the Inbox can share a conversation with an
        // unread message in Trash. Leave that conversation out of the
        // filtered account total unless it has unread mail elsewhere too.
        // A single message can itself have both labels on Gmail.
        if away
            && (inbox || sent || archive || other_folder)
            && (self.messages
                || !self
                    .unread_outside
                    .query_row([item.thread_id], |row| row.get::<_, bool>(0))?)
        {
            let overlap = &mut counts.spam_trash_overlap;
            overlap.inbox += i64::from(inbox);
            overlap.sent += i64::from(sent);
            overlap.archive += i64::from(archive);
            for folder in &item.folders {
                if !self.standard.contains(folder) && !self.inside_away.contains(folder) {
                    *overlap.folders.entry(*folder).or_default() += 1;
                }
            }
        }
        if !inbox {
            return Ok(());
        }
        counts.inbox += 1;
        match item.tab {
            Tab::Unrouted => self.unrouted.push((item.thread_id, index)),
            Tab::Important => counts.important += 1,
            Tab::Other => counts.other += 1,
            Tab::Category(label) => *self.labels[index].entry(label).or_default() += 1,
            Tab::Elsewhere => {}
        }
        Ok(())
    }

    /// Splits the unrouted inbox mail into Important and Other.
    fn add_unrouted(&mut self, conn: &Connection) -> Result<()> {
        if self.unrouted.is_empty() {
            return Ok(());
        }
        let mut threads = self
            .unrouted
            .iter()
            .map(|(thread_id, _)| *thread_id)
            .collect::<Vec<_>>();
        threads.sort_unstable();
        threads.dedup();
        let mut automated = Vec::with_capacity(threads.len());
        let mut stmt = conn.prepare(NEWEST_INCOMING_SQL)?;
        let mut rows = stmt.query([serde_json::to_string(&threads)?])?;
        while let Some(row) = rows.next()? {
            automated.push((row.get::<_, i64>(0)?, row.get::<_, Option<bool>>(1)?));
        }
        for (thread_id, index) in std::mem::take(&mut self.unrouted) {
            let found = automated
                .binary_search_by_key(&thread_id, |(id, _)| *id)
                .ok()
                .and_then(|position| automated[position].1);
            let counts = &mut self.counts[index];
            match found {
                Some(false) => counts.important += 1,
                Some(true) => counts.other += 1,
                None => {}
            }
        }
        Ok(())
    }

    /// Adds each account's unread mail per manual label.
    fn add_labels(&mut self, conn: &Connection, sql: &str) -> Result<()> {
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            if let Some(&index) = self.positions.get(&row.get::<_, i64>(0)?) {
                *self.labels[index].entry(row.get(1)?).or_default() += row.get::<_, i64>(2)?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Vec<MailboxBadgeCounts> {
        let sorted = |list: Vec<(i64, i64)>| {
            let mut list = list;
            list.sort_unstable();
            list
        };
        self.counts
            .into_iter()
            .zip(self.folders)
            .zip(self.labels)
            .map(|((mut counts, folders), labels)| {
                counts.folders = sorted(
                    folders
                        .into_iter()
                        .map(|(folder, (count, _))| (folder, count))
                        .collect(),
                );
                counts.labels = sorted(labels.into_iter().collect());
                counts
            })
            .collect()
    }
}

fn tally_conversations(conn: &Connection, tally: &mut Tally<'_>) -> Result<()> {
    let starred = conn
        .prepare(&with_ids(conn, starred_conversations_sql())?)?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?;
    let mut stmt = conn.prepare(CONVERSATION_ROWS_SQL)?;
    let mut rows = stmt.query([])?;
    let mut item = Item::default();
    let mut started = false;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        if !started || id != item.id {
            if started {
                tally.add(&mut item)?;
            }
            item.start(id, row.get(1)?, Tab::routed(row.get_ref(2)?));
            item.snoozed = row.get(3)?;
            item.starred = starred.contains(&id);
            item.thread_id = id;
            started = true;
        }
        item.folders.extend(row.get::<_, Option<i64>>(4)?);
        item.folders.extend(row.get::<_, Option<i64>>(5)?);
    }
    if started {
        tally.add(&mut item)?;
    }
    Ok(())
}

fn tally_messages(conn: &Connection, tally: &mut Tally<'_>) -> Result<()> {
    let mut stmt = conn.prepare(MESSAGE_ROWS_SQL)?;
    let mut rows = stmt.query([])?;
    let mut item = Item::default();
    let mut started = false;
    while let Some(row) = rows.next()? {
        let id = row.get::<_, i64>(0)?;
        if !started || id != item.id {
            if started {
                tally.add(&mut item)?;
            }
            item.start(id, row.get(1)?, Tab::routed(row.get_ref(2)?));
            item.snoozed = row.get(3)?;
            item.starred = row.get(4)?;
            item.thread_id = row.get(7)?;
            started = true;
        }
        item.folders.extend(row.get::<_, Option<i64>>(5)?);
        item.folders.extend(row.get::<_, Option<i64>>(6)?);
    }
    if started {
        tally.add(&mut item)?;
    }
    Ok(())
}

/// Every account's drafts, as conversations or messages. Draft folders are
/// normally tiny. Starting from those folders uses the existing folder and
/// message indexes and avoids inspecting every inbox row; `CROSS JOIN` keeps
/// the folders the outer loop.
fn drafts_sql(messages: bool) -> String {
    let counted = if messages { "id" } else { "thread_id" };
    format!(
        "SELECT m.account_id, COUNT(DISTINCT m.{counted})
         FROM folders f
         CROSS JOIN messages m ON m.folder_id = f.id
         WHERE f.role = 'drafts' AND m.thread_id IS NOT NULL AND {}
         GROUP BY m.account_id",
        in_drafts()
    )
}

/// Which built-in mailboxes of each account hold mail, read or not, as
/// `threads::list` lists them in either grouping (#665). Each answer stops
/// at the first mail an index finds: a starred conversation's starred
/// message outside Trash and Spam, a message in a Spam, Trash or Scheduled
/// folder, one in an Archive that isn't in the Inbox as well, or one of the few
/// snoozes and scheduled sends. An Archive also holds the mail that is only on
/// the server, which its list tells of, as far as the last check could count
/// it: read mail over IMAP alone, unread mail over JMAP and Exchange too. The
/// index that finds the mail of a folder is named: with most mail in one
/// folder, the planner goes through all of it in an index of the
/// conversations, for each folder that is empty.
fn non_empty_sql(messages: bool) -> String {
    // Archive leaves out what is also in the Inbox, of a conversation any
    // message.
    let in_inbox = in_any(&format!(
        "SELECT f.id FROM folders f WHERE f.role = '{}'",
        roles::INBOX
    ));
    let not_in_inbox = if messages {
        format!("AND NOT {in_inbox}")
    } else {
        format!(
            "AND NOT EXISTS (SELECT 1 FROM messages m
                             WHERE m.thread_id = held.thread_id AND {in_inbox})"
        )
    };
    let in_folders = |folders: &str, and: &str| {
        format!(
            "EXISTS (SELECT 1 FROM folders f
                     CROSS JOIN messages {name} INDEXED BY idx_messages_folder_uid
                             ON {name}.folder_id = f.id
                     WHERE f.account_id = a.id AND f.{folders}
                       AND {name}.thread_id IS NOT NULL {and})
             OR ((a.provider = 'gmail' OR a.mail_protocol = 'jmap') AND EXISTS (
                     SELECT 1 FROM folders f
                     CROSS JOIN message_folders mf ON mf.folder_id = f.id
                     CROSS JOIN messages {name} ON {name}.id = mf.message_id
                     WHERE f.account_id = a.id AND f.{folders}
                       AND {name}.thread_id IS NOT NULL {and}))",
            // As the condition calls the message it is about.
            name = if messages { "m" } else { "held" },
        )
    };
    let in_role = |role: &str| in_folders(&format!("role = '{role}'"), "");
    let archived = super::folders::ARCHIVED;
    format!(
        "SELECT a.id,
                EXISTS (SELECT 1 FROM threads t INDEXED BY idx_threads_starred
                        WHERE t.account_id = a.id AND t.starred_count > 0
                          AND EXISTS (SELECT 1 FROM messages m
                                      WHERE m.thread_id = t.id AND m.is_starred = 1
                                        AND {starred})),
                EXISTS (SELECT 1 FROM snoozes s CROSS JOIN threads t ON t.id = s.thread_id
                        WHERE t.account_id = a.id
                          AND EXISTS (SELECT 1 FROM messages m WHERE m.thread_id = t.id)),
                EXISTS (SELECT 1 FROM pending_actions pa
                        CROSS JOIN messages m ON m.id = pa.message_id
                        WHERE m.account_id = a.id AND m.is_draft = 1
                          AND m.thread_id IS NOT NULL AND {SCHEDULED_SEND})
                    OR {},
                {},
                {},
                {}
                    OR EXISTS (SELECT 1 FROM folders f
                               WHERE f.account_id = a.id AND f.id IN {archived}
                                 AND (f.server_messages > 0 OR f.server_only_unseen > 0))
         FROM accounts a",
        in_role(roles::SCHEDULED),
        in_role(roles::SPAM),
        in_role(roles::TRASH),
        in_folders(&format!("id IN {archived}"), &not_in_inbox),
        starred = not_in_trash_or_spam(),
    )
}

/// Return the sidebar's badges for every account. One pass over the unread
/// mail fills in the folders, mailboxes and inbox tabs of all accounts, so a
/// refresh does not grow with the number of accounts or folders, and costs
/// nothing for mail that is read. Badges count what the mail list shows:
/// conversations, or messages. Which mailboxes hold any mail takes a few
/// index lookups per account.
pub fn mailbox_badge_counts(
    conn: &Connection,
    grouping: MailGrouping,
) -> Result<Vec<MailboxBadgeCounts>> {
    let messages = grouping == MailGrouping::Messages;
    // All badges are of the same moment, also while mail is stored or a folder
    // moves: the statements have the ids of the folders written in.
    let conn = &conn.unchecked_transaction()?;
    let mut tally = Tally::new(conn, messages)?;
    if messages {
        tally_messages(conn, &mut tally)?;
    } else {
        tally_conversations(conn, &mut tally)?;
    }
    tally.add_unrouted(conn)?;
    tally.add_labels(conn, &with_ids(conn, labels_sql(messages))?)?;

    let mut drafts = conn.prepare(&drafts_sql(messages))?;
    for row in drafts.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))? {
        let (account_id, value) = row?;
        if let Some(index) = tally.positions.get(&account_id) {
            tally.counts[*index].drafts = value;
        }
    }

    let mut non_empty = conn.prepare(&with_ids(conn, non_empty_sql(messages))?)?;
    let rows = non_empty.query_map([], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            NonEmptyMailboxes {
                starred: row.get(1)?,
                snoozed: row.get(2)?,
                scheduled: row.get(3)?,
                spam: row.get(4)?,
                trash: row.get(5)?,
                archive: row.get(6)?,
            },
        ))
    })?;
    for row in rows {
        let (account_id, value) = row?;
        if let Some(index) = tally.positions.get(&account_id) {
            tally.counts[*index].non_empty = value;
        }
    }

    Ok(tally.finish())
}

/// The unread mail in the Inboxes that new-mail notifications cover, as the
/// sidebar counts it, for the badge on the app icon: all of it with the
/// "all" scope, the chosen tabs' with "tabs", and otherwise the Important
/// tab's, as notifications fall back to. The accounts in `quiet` show no
/// notifications and don't count.
pub fn notified_unread(
    badges: &[MailboxBadgeCounts],
    settings: &Settings,
    quiet: &BTreeSet<i64>,
) -> i64 {
    let tabs = settings
        .notification_tabs
        .iter()
        .map(String::as_str)
        .collect::<BTreeSet<_>>();
    badges
        .iter()
        .filter(|counts| !quiet.contains(&counts.account_id))
        .map(|counts| match settings.notification_scope.as_str() {
            "all" => counts.inbox,
            "tabs" => tabs.iter().map(|tab| tab_unread(counts, tab)).sum(),
            _ => counts.important,
        })
        .sum()
}

/// The unread inbox mail one notification tab key ("important", "other" or
/// "label:<id>") stands for.
fn tab_unread(counts: &MailboxBadgeCounts, tab: &str) -> i64 {
    let find = |list: &[(i64, i64)], id: &str| {
        id.parse::<i64>()
            .ok()
            .and_then(|id| list.binary_search_by_key(&id, |(key, _)| *key).ok())
            .map_or(0, |position| list[position].1)
    };
    match tab {
        "important" => counts.important,
        "other" => counts.other,
        tab => tab
            .strip_prefix("label:")
            .map_or(0, |label| find(&counts.labels, label)),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn labels_are_counted_from_the_unread_conversations_after_a_first_sync() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch("PRAGMA optimize=0x10002;").unwrap();
        let sql = with_ids(&conn, labels_sql(false)).unwrap();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map([], |row| row.get("detail"))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let look_up =
            "SEARCH ml USING COVERING INDEX sqlite_autoindex_message_labels_1 (message_id=?)";
        assert!(plan.iter().any(|step| step == look_up), "{plan:?}");
    }

    #[test]
    fn the_app_icon_counts_what_notifications_cover() {
        let counts = |account_id, inbox, important, other| MailboxBadgeCounts {
            account_id,
            inbox,
            important,
            other,
            labels: vec![(2, 4), (9, 50)],
            ..Default::default()
        };
        let badges = [counts(1, 10, 6, 1), counts(2, 20, 5, 2)];
        let none = BTreeSet::new();
        let mut settings = Settings::default();
        assert_eq!(settings.notification_scope, "important");
        assert_eq!(notified_unread(&badges, &settings, &none), 11);

        settings.notification_scope = "all".into();
        assert_eq!(notified_unread(&badges, &settings, &none), 30);
        // An account without notifications is left out.
        assert_eq!(notified_unread(&badges, &settings, &[2].into()), 10);

        // A tab chosen twice counts once; unknown keys count nothing.
        settings.notification_scope = "tabs".into();
        settings.notification_tabs = [
            "other", "label:2", "split:7", "split:8", "other", "nonsense",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(notified_unread(&badges, &settings, &none), 2 * 4 + 1 + 2);

        // A scope from a newer version falls back to Important, as
        // notifications do.
        settings.notification_scope = "starred".into();
        assert_eq!(notified_unread(&badges, &settings, &none), 11);
        assert_eq!(notified_unread(&[], &settings, &none), 0);
    }

    fn test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrations::run(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, mail_protocol, settings_json)
             VALUES (1,'t@x.com','generic','password','t','h',993,'h',587,0,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES (1,1,'INBOX','inbox')",
            [],
        )
        .unwrap();
        conn
    }

    fn seed_thread(conn: &Connection, id: i64, unread: i64, automated: bool) {
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (?1, 1, 'subj', ?2, 1000)",
            params![id, unread],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, uid, message_id, subject,
             from_addr, date, is_read, is_automated, is_draft, is_outgoing)
             VALUES (?1, 1, 1, ?1, 'mid-' || ?1, 'subj', 'a@b.c', 1000, ?2, ?3, 0, 0)",
            params![id, (unread == 0) as i64, automated as i64],
        )
        .unwrap();
    }

    #[test]
    fn native_sidebar_badges_follow_read_and_draft_mutations() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, sort_order, mail_protocol, settings_json)
             VALUES (2,'two@x.com','generic','password','two','h',993,'h',587,0,1,'imap','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        seed_thread(&conn, 1, 1, false);
        conn.execute_batch(
            "UPDATE messages SET is_starred = 1 WHERE thread_id = 1;
             UPDATE threads SET starred_count = 1 WHERE id = 1;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (2,1,'Drafts','drafts')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (2,1,'draft',0,2000)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, subject, from_addr,
             date, is_read, is_draft, is_outgoing)
             VALUES (2,1,2,'draft','t@x.com',2000,1,1,1)",
            [],
        )
        .unwrap();

        let badges = mailbox_badge_counts(&conn, MailGrouping::Conversations).unwrap();
        assert_eq!(
            badges,
            vec![
                MailboxBadgeCounts {
                    account_id: 1,
                    inbox: 1,
                    starred: 1,
                    drafts: 1,
                    important: 1,
                    folders: vec![(1, 1)],
                    non_empty: NonEmptyMailboxes {
                        starred: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                MailboxBadgeCounts {
                    account_id: 2,
                    ..Default::default()
                },
            ]
        );

        conn.execute("UPDATE threads SET unread_count = 0 WHERE id = 1", [])
            .unwrap();
        let badges = mailbox_badge_counts(&conn, MailGrouping::Conversations).unwrap();
        assert_eq!(
            badges[0],
            MailboxBadgeCounts {
                account_id: 1,
                drafts: 1,
                // Starred holds the conversation, read now.
                non_empty: NonEmptyMailboxes {
                    starred: true,
                    ..Default::default()
                },
                ..Default::default()
            }
        );
    }

    #[test]
    fn native_sidebar_badges_count_gmail_links_once_and_exclude_snoozed_inbox() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO accounts (id, email, provider, auth_kind, username,
             incoming_host, incoming_port, smtp_host, smtp_port, created_at, sort_order, mail_protocol, settings_json)
             VALUES (2,'gmail@x.com','gmail','oauth2','gmail','h',993,'h',587,0,1,'gmail','{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (2,2,'All Mail','all'), (3,2,'INBOX','inbox'), (4,2,'Drafts','drafts')",
            [],
        )
        .unwrap();

        seed_thread(&conn, 1, 1, false);
        seed_thread(&conn, 2, 1, false);
        conn.execute_batch(
            "UPDATE messages SET is_starred = 1 WHERE thread_id = 1;
             UPDATE threads SET starred_count = 1 WHERE id = 1;",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO snoozes (thread_id, account_id, wake_at) VALUES (1,1,9999)",
            [],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, starred_count,
             last_message_at) VALUES (3,2,'gmail',2,1,1000)",
            [],
        )
        .unwrap();
        for (date, starred) in [(1000, true), (1001, false)] {
            conn.execute(
                "INSERT INTO messages (thread_id, account_id, folder_id, subject, date, is_starred)
                 VALUES (3,2,2,'gmail',?1,?2)",
                params![date, starred],
            )
            .unwrap();
            let message_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO message_folders (message_id, folder_id) VALUES (?1,3)",
                [message_id],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO threads (id, account_id, subject_norm, unread_count, last_message_at)
             VALUES (4,2,'draft',0,1002)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, subject, date, is_draft)
             VALUES (4,2,4,'draft',1002,1)",
            [],
        )
        .unwrap();

        assert_eq!(
            mailbox_badge_counts(&conn, MailGrouping::Conversations).unwrap(),
            vec![
                MailboxBadgeCounts {
                    account_id: 1,
                    inbox: 1,
                    starred: 1,
                    important: 1,
                    // The folder lists the snoozed conversation too.
                    folders: vec![(1, 2)],
                    non_empty: NonEmptyMailboxes {
                        starred: true,
                        snoozed: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                MailboxBadgeCounts {
                    account_id: 2,
                    inbox: 1,
                    starred: 1,
                    drafts: 1,
                    important: 1,
                    folders: vec![(2, 1), (3, 1)],
                    non_empty: NonEmptyMailboxes {
                        starred: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ]
        );
    }

    #[test]
    fn account_counts_can_leave_out_conversations_unread_only_in_spam_or_trash() {
        let conn = test_db();
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (2,1,'Junk','spam'), (3,1,'Deleted','trash'), (4,1,'Projects',NULL);
             INSERT INTO threads (id, account_id, unread_count) VALUES (1,1,1), (2,1,2);
             INSERT INTO messages (thread_id, account_id, folder_id, date, is_read) VALUES
             (1,1,1,1,1), (1,1,4,2,1), (1,1,3,3,0),
             (2,1,1,4,0), (2,1,2,5,0);",
        )
        .unwrap();
        let badges = |grouping| mailbox_badge_counts(&conn, grouping).unwrap().remove(0);
        let threads = badges(MailGrouping::Conversations);
        // Both list rows are unread. Only the second conversation has any
        // unread mail left when the account leaves out Spam and Trash.
        assert_eq!((threads.inbox, threads.spam, threads.trash), (2, 1, 1));
        assert_eq!(threads.spam_trash_overlap.inbox, 1);
        assert_eq!(threads.spam_trash_overlap.folders, HashMap::from([(4, 1)]));
        let messages = badges(MailGrouping::Messages);
        assert_eq!((messages.inbox, messages.spam, messages.trash), (1, 1, 1));
        assert_eq!(messages.spam_trash_overlap, Default::default());

        // Gmail can put the same message in both the Inbox and Spam.
        conn.execute_batch(
            "UPDATE accounts SET provider = 'gmail', mail_protocol = 'gmail' WHERE id = 1;
             INSERT INTO message_folders (message_id, folder_id)
             SELECT id, 2 FROM messages WHERE thread_id = 2 AND folder_id = 1;",
        )
        .unwrap();
        assert_eq!(
            badges(MailGrouping::Conversations).spam_trash_overlap.inbox,
            2
        );
        assert_eq!(badges(MailGrouping::Messages).spam_trash_overlap.inbox, 1);
    }

    /// An account's count without Spam and Trash also leaves out the folders
    /// inside them (#1622), each of which keeps its own count.
    #[test]
    fn folders_inside_trash_and_spam_are_left_out_with_them() {
        let conn = test_db();
        crate::db::testutil::seed_folders_inside_trash(&conn);
        // Conversations unread in: a folder inside Trash, the same and the
        // Inbox, and Projects. One is read in Projects and unread in Trash's.
        conn.execute_batch(
            "INSERT INTO threads (id, account_id, unread_count, starred_count) VALUES
             (1,1,1,1), (2,1,2,1), (3,1,1,1), (4,1,1,1);
             INSERT INTO messages (thread_id, account_id, folder_id, date, is_read, is_starred)
             VALUES (1,1,4,1,0,1), (2,1,3,2,0,1), (2,1,1,3,0,0), (3,1,9,4,0,1),
                    (4,1,6,5,0,1), (4,1,9,6,1,0);",
        )
        .unwrap();
        for (grouping, projects, overlap) in [
            (
                MailGrouping::Conversations,
                2,
                vec![(3, 1), (4, 1), (6, 1), (9, 1)],
            ),
            (MailGrouping::Messages, 1, vec![(3, 1), (4, 1), (6, 1)]),
        ] {
            let badges = mailbox_badge_counts(&conn, grouping).unwrap().remove(0);
            assert_eq!(badges.starred, 1, "{grouping:?}");
            assert_eq!((badges.inbox, badges.trash, badges.spam), (1, 0, 0));
            assert_eq!(
                badges.folders,
                [(1, 1), (3, 1), (4, 1), (6, 1), (9, projects)]
            );
            assert_eq!(badges.spam_trash_overlap.inbox, 0, "{grouping:?}");
            assert_eq!(
                badges.spam_trash_overlap.folders,
                HashMap::from_iter(overlap),
                "{grouping:?}"
            );
        }
    }

    /// These run once for each conversation, so they don't look for the
    /// folders inside Trash and Spam each time.
    #[test]
    fn a_look_at_one_conversation_does_not_look_for_folders() {
        let conn = test_db();
        crate::db::testutil::seed_folders_inside_trash(&conn);
        let tally = Tally::new(&conn, false).unwrap();
        for statement in [&tally.unread_outside, &tally.in_sent] {
            let sql = statement.expanded_sql().unwrap();
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(plan.iter().any(|step| step.contains("idx_messages_thread")));
            let looks = |step: &String| step.contains(" f ") || step.contains("tree");
            assert!(!plan.iter().any(looks), "{plan:#?}");
        }
    }

    #[test]
    fn message_badges_count_unread_messages() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        let (thread_id, _) =
            crate::db::testutil::seed_message(&conn, "a@b.dev", "two unread", false);
        let (own_thread, reply) =
            crate::db::testutil::seed_message(&conn, "a@b.dev", "re: two unread", false);
        conn.execute(
            "UPDATE messages SET thread_id = ?1, is_starred = 1, uid = 10000 + id WHERE id = ?2",
            params![thread_id, reply],
        )
        .unwrap();
        conn.execute("DELETE FROM threads WHERE id = ?1", [own_thread])
            .unwrap();
        crate::db::repo::threads::recompute(&conn, thread_id).unwrap();

        let conversations = mailbox_badge_counts(&conn, MailGrouping::Conversations).unwrap();
        assert_eq!((conversations[0].inbox, conversations[0].starred), (1, 1));
        let messages = mailbox_badge_counts(&conn, MailGrouping::Messages).unwrap();
        assert_eq!((messages[0].inbox, messages[0].starred), (2, 1));
    }

    /// Adds a thread whose one incoming message is in the inbox.
    fn routed_thread(conn: &Connection, id: i64, routed_tab: Option<&str>, automated: bool) {
        seed_thread(conn, id, 1, automated);
        conn.execute(
            "UPDATE threads SET routed_tab = ?2 WHERE id = ?1",
            params![id, routed_tab],
        )
        .unwrap();
    }

    fn append_incoming(conn: &Connection, thread_id: i64, date: i64, automated: bool) {
        conn.execute(
            "INSERT INTO messages (thread_id, account_id, folder_id, subject,
             from_addr, date, is_read, is_automated, is_draft, is_outgoing)
             VALUES (?1, 1, 1, 'follow-up', 'reply@b.c', ?2, 0, ?3, 0, 0)",
            params![thread_id, date, automated as i64],
        )
        .unwrap();
        crate::db::repo::threads::recompute(conn, thread_id).unwrap();
    }

    #[test]
    fn the_inbox_splits_by_route_or_by_the_newest_incoming_message() {
        let conn = test_db();
        routed_thread(&conn, 1, None, false);
        routed_thread(&conn, 2, Some("pending"), true);
        routed_thread(&conn, 3, Some("other"), false);
        routed_thread(&conn, 4, Some("label:2"), false);
        // A route nothing lists any more, such as one to a deleted split.
        routed_thread(&conn, 5, Some("split:7"), false);
        // A human reply after a notification moves the conversation to
        // Important, and a notification after a reply to Other.
        routed_thread(&conn, 6, None, true);
        append_incoming(&conn, 6, 2000, false);
        routed_thread(&conn, 7, None, false);
        append_incoming(&conn, 7, 2000, true);

        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let badges = &mailbox_badge_counts(&conn, grouping).unwrap()[0];
            let per_message = i64::from(grouping == MailGrouping::Messages);
            assert_eq!(badges.inbox, 7 + 2 * per_message, "{grouping:?}");
            assert_eq!(badges.important, 2 + per_message, "{grouping:?}");
            assert_eq!(badges.other, 3 + per_message, "{grouping:?}");
            assert_eq!(badges.labels, vec![(2, 1)], "{grouping:?}");
        }
    }

    /// A small xorshift generator, so the mailbox below is the same each run.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % sides
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.roll(100) < percent
        }
    }

    const SETTINGS: &str =
        "{\"connection\":{\"incomingSecurity\":\"tls\",\"smtpSecurity\":\"tls\"}}";

    /// An IMAP and a Gmail account with every case the badges mirror: Gmail
    /// label links, two Trash folders, nested folders, snoozes, every route,
    /// drafts, sent mail, stars and manual labels.
    pub(in crate::db::repo) fn varied_mailbox() -> Connection {
        let conn = crate::db::testutil::conn();
        conn.execute_batch(&format!(
            "INSERT INTO accounts (id, email, provider, auth_kind, username, incoming_host,
             incoming_port, smtp_host, smtp_port, created_at, sort_order, mail_protocol,
             settings_json) VALUES
             (1,'imap@test.dev','generic','password','i','h',993,'h',587,0,0,'imap','{SETTINGS}'),
             (2,'gmail@test.dev','gmail','oauth2','g','h',993,'h',587,0,1,'gmail','{SETTINGS}');
             INSERT INTO folders (id, account_id, path, role, parent_id) VALUES
             (1,1,'INBOX','inbox',NULL), (2,1,'Sent','sent',NULL),
             (3,1,'Archive','archive',NULL), (4,1,'Junk','spam',NULL),
             (5,1,'Trash','trash',NULL), (6,1,'Deleted Items','trash',NULL),
             (7,1,'Drafts','drafts',NULL), (8,1,'Projects',NULL,NULL),
             (9,1,'Projects/Launch',NULL,8), (10,1,'INBOX/Receipts',NULL,1),
             (11,2,'[Gmail]/All Mail','all',NULL), (12,2,'INBOX','inbox',NULL),
             (13,2,'[Gmail]/Sent Mail','sent',NULL), (14,2,'[Gmail]/Spam','spam',NULL),
             (15,2,'[Gmail]/Trash','trash',NULL), (16,2,'[Gmail]/Drafts','drafts',NULL),
             (17,2,'Archive','archive',NULL);
             INSERT INTO labels (id, name, color, keyword, position, is_auto, scope,
             owner_account_id, origin) VALUES
             (20,'Work','#fff','Work',0,0,'global',NULL,'user'),
             (21,'Travel','#fff','Travel',1,0,'account',2,'provider');"
        ))
        .unwrap();
        let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
        let routes = [
            None,
            Some("pending"),
            Some("important"),
            Some("other"),
            Some("label:1"),
            Some("label:3"),
            Some("split:7"),
        ];
        let mut thread_id = 0;
        let mut date = 1_000;
        for account_id in [1, 2] {
            for _ in 0..60 {
                thread_id += 1;
                let route = routes[dice.roll(routes.len() as u64) as usize];
                conn.execute(
                    "INSERT INTO threads (id, account_id, subject_norm, routed_tab)
                     VALUES (?1, ?2, 's', ?3)",
                    params![thread_id, account_id, route],
                )
                .unwrap();
                if dice.chance(10) {
                    conn.execute(
                        "INSERT INTO snoozes (thread_id, account_id, wake_at) VALUES (?1, ?2, 9999)",
                        params![thread_id, account_id],
                    )
                    .unwrap();
                }
                for _ in 0..=dice.roll(3) {
                    date += 1;
                    let draft = dice.chance(5);
                    let outgoing = draft || dice.chance(20);
                    // Sent mail is read, except some imported mail.
                    let read = draft || dice.chance(if outgoing { 90 } else { 60 });
                    let (folder, links): (i64, Vec<i64>) = if account_id == 1 {
                        let folder = match (draft, outgoing) {
                            (true, _) => 7,
                            (_, true) => 2,
                            _ => [1, 1, 1, 3, 3, 4, 5, 6, 8, 9, 10][dice.roll(11) as usize],
                        };
                        (folder, Vec::new())
                    } else if draft {
                        // Gmail keeps the label of a draft in Trash.
                        if thread_id % 2 == 0 {
                            (15, vec![11, 15, 16])
                        } else {
                            (16, vec![11, 16])
                        }
                    } else if outgoing && date % 4 == 0 {
                        // Gmail keeps the Sent label of mail in Trash.
                        (15, vec![13, 15])
                    } else if outgoing {
                        (11, vec![13])
                    } else {
                        match dice.roll(7) {
                            0..=2 => (11, vec![12]),
                            3 => (14, vec![14]),
                            4 => (15, vec![15]),
                            5 => (11, vec![17, 12]),
                            _ => (11, vec![17]),
                        }
                    };
                    conn.execute(
                        "INSERT INTO messages (thread_id, account_id, folder_id, subject, from_addr,
                         date, is_read, is_starred, is_draft, is_outgoing, is_automated)
                         VALUES (?1, ?2, ?3, 's', 'a@b.c', ?4, ?5, ?6, ?7, ?8, ?9)",
                        params![
                            thread_id,
                            account_id,
                            folder,
                            date,
                            read,
                            dice.chance(15),
                            draft,
                            outgoing,
                            dice.chance(50)
                        ],
                    )
                    .unwrap();
                    let message_id = conn.last_insert_rowid();
                    for link in links {
                        conn.execute(
                            "INSERT INTO message_folders (message_id, folder_id) VALUES (?1, ?2)",
                            params![message_id, link],
                        )
                        .unwrap();
                    }
                    for (label, owner) in [(20, None), (21, Some(2))] {
                        if owner.is_none_or(|owner| owner == account_id) && dice.chance(20) {
                            conn.execute(
                                "INSERT INTO message_labels (message_id, label_id) VALUES (?1, ?2)",
                                params![message_id, label],
                            )
                            .unwrap();
                        }
                    }
                }
                crate::db::repo::threads::recompute(&conn, thread_id).unwrap();
            }
        }
        // Some drafts wait in Scheduled.
        conn.execute(
            "INSERT INTO pending_actions (account_id, kind, message_id, payload, created_at)
             SELECT account_id, 'send', id, '{\"scheduled\":true}', 0 FROM messages
             WHERE is_draft = 1 AND id % 3 = 0",
            [],
        )
        .unwrap();
        conn
    }

    #[test]
    fn every_badge_counts_the_unread_rows_its_list_shows() {
        use crate::db::repo::threads::{self, ListArgs, TabFilter};
        use crate::models::View;

        let conn = varied_mailbox();
        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let messages = grouping == MailGrouping::Messages;
            // What a list shows: its rows, and the unread ones among them.
            let list = |account_id, view, folder_id, tab| {
                let args = ListArgs {
                    view,
                    tab,
                    account_id: Some(account_id),
                    account_ids: None,
                    folder_id,
                    cursor: None,
                    limit: 10_000,
                    order: crate::models::ListOrder::NewestFirst,
                };
                if messages {
                    let page = threads::list_messages(&conn, &args, None).unwrap();
                    let unread = page.messages.iter().filter(|m| !m.is_read && !m.is_draft);
                    (page.messages.len() as i64, unread.count() as i64)
                } else {
                    let page = threads::list(&conn, &args).unwrap();
                    let unread = page.threads.iter().filter(|t| t.unread_count > 0);
                    (page.threads.len() as i64, unread.count() as i64)
                }
            };
            let unread =
                |account_id, view, folder_id, tab| list(account_id, view, folder_id, tab).1;
            let badges = mailbox_badge_counts(&conn, grouping).unwrap();
            assert_eq!(badges.len(), 2);
            for badge in &badges {
                let account = badge.account_id;
                let context = format!("{grouping:?}, account {account}");
                assert_eq!(
                    badge.inbox,
                    unread(account, View::Inbox, None, None),
                    "{context}"
                );
                assert_eq!(
                    badge.starred,
                    unread(account, View::Starred, None, None),
                    "{context}"
                );
                assert_eq!(
                    badge.sent,
                    unread(account, View::Sent, None, None),
                    "{context}"
                );
                assert_eq!(
                    badge.archive,
                    unread(account, View::Done, None, None),
                    "{context}"
                );
                assert_eq!(
                    badge.spam,
                    unread(account, View::Spam, None, None),
                    "{context}"
                );
                assert_eq!(
                    badge.trash,
                    unread(account, View::Trash, None, None),
                    "{context}"
                );
                // Drafts counts every draft the list holds.
                assert_eq!(
                    badge.drafts,
                    list(account, View::Drafts, None, None).0,
                    "{context}"
                );
                assert_eq!(
                    badge.important,
                    unread(account, View::Inbox, None, Some(TabFilter::Important)),
                    "{context}"
                );
                assert_eq!(
                    badge.other,
                    unread(account, View::Inbox, None, Some(TabFilter::Other)),
                    "{context}"
                );
                let folders = badge.folders.iter().copied().collect::<HashMap<_, _>>();
                let account_folders = conn
                    .prepare("SELECT id FROM folders WHERE account_id = ?1")
                    .unwrap()
                    .query_map([account], |row| row.get::<_, i64>(0))
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                for folder in account_folders {
                    assert_eq!(
                        folders.get(&folder).copied().unwrap_or_default(),
                        unread(account, View::All, Some(folder), None),
                        "{context}, folder {folder}"
                    );
                }
                let labels = badge.labels.iter().copied().collect::<HashMap<_, _>>();
                for category in 1..=4 {
                    assert_eq!(
                        labels.get(&category).copied().unwrap_or_default(),
                        unread(
                            account,
                            View::Inbox,
                            None,
                            Some(TabFilter::AutoLabel(category))
                        ),
                        "{context}, category {category}"
                    );
                }
                for label in [20, 21] {
                    assert_eq!(
                        labels.get(&label).copied().unwrap_or_default(),
                        unread(
                            account,
                            View::All,
                            None,
                            Some(TabFilter::ManualLabel(label))
                        ),
                        "{context}, label {label}"
                    );
                }
            }
            // The mailbox exercises each case, so the comparisons above are
            // not all of zeros.
            let [imap, gmail] = &badges[..] else {
                unreachable!()
            };
            for (case, count) in [
                ("inbox", imap.inbox + gmail.inbox),
                ("sent", imap.sent + gmail.sent),
                ("archive", imap.archive + gmail.archive),
                ("spam", imap.spam + gmail.spam),
                ("trash", imap.trash + gmail.trash),
                ("important", imap.important + gmail.important),
                ("other", imap.other + gmail.other),
                ("drafts", imap.drafts + gmail.drafts),
                ("starred", imap.starred + gmail.starred),
                ("nested folder", folders_of(imap, 9)),
                ("second Trash", folders_of(imap, 6)),
                ("Gmail inbox link", folders_of(gmail, 12)),
                ("category", labels_of(imap, 1) + labels_of(gmail, 3)),
                ("global label", labels_of(imap, 20) + labels_of(gmail, 20)),
                ("Gmail label", labels_of(gmail, 21)),
            ] {
                assert!(count > 0, "{grouping:?}: no unread {case} mail to compare");
            }
        }
    }

    #[test]
    fn a_mailbox_holds_mail_exactly_while_its_list_shows_some() {
        use crate::db::repo::threads::{self, ListArgs};
        use crate::models::View;

        let shows = |conn: &Connection, grouping, account_id, view| {
            let args = ListArgs {
                view,
                tab: None,
                account_id: Some(account_id),
                account_ids: None,
                folder_id: None,
                cursor: None,
                limit: 1,
                order: crate::models::ListOrder::NewestFirst,
            };
            if grouping == MailGrouping::Messages {
                !threads::list_messages(conn, &args, None)
                    .unwrap()
                    .messages
                    .is_empty()
            } else {
                !threads::list(conn, &args).unwrap().threads.is_empty()
            }
        };
        // Whether each mailbox of each account holds mail, checked against
        // its list in both groupings.
        let compare = |conn: &Connection| {
            let mut held = Vec::new();
            for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
                for badge in mailbox_badge_counts(conn, grouping).unwrap() {
                    let account = badge.account_id;
                    let non_empty = badge.non_empty;
                    for (view, holds) in [
                        (View::Starred, non_empty.starred),
                        (View::Snoozed, non_empty.snoozed),
                        (View::Scheduled, non_empty.scheduled),
                        (View::Spam, non_empty.spam),
                        (View::Trash, non_empty.trash),
                        (View::Done, non_empty.archive),
                    ] {
                        assert_eq!(
                            holds,
                            shows(conn, grouping, account, view),
                            "{grouping:?}, account {account}, {view:?}"
                        );
                        held.push(holds);
                    }
                }
            }
            held
        };

        let conn = varied_mailbox();
        assert!(
            compare(&conn).into_iter().all(|holds| holds),
            "each mailbox of both accounts holds mail to compare"
        );

        // Stars only on mail in Spam and Trash leave Starred empty, while
        // Spam and Trash still hold that mail.
        conn.execute_batch(
            "UPDATE messages SET is_starred = folder_id IN (4, 5, 6, 14, 15);
             UPDATE threads SET starred_count = (SELECT COUNT(*) FROM messages m
                                                 WHERE m.thread_id = threads.id
                                                   AND m.is_starred = 1);",
        )
        .unwrap();
        let held = compare(&conn);
        assert!(
            held.chunks(6)
                .all(|views| !views[0] && views[3] && views[4]),
            "{held:?}"
        );

        // The sends went out, the snoozes and stars ended, and Spam and
        // Trash were emptied into the archives.
        conn.execute_batch(
            "UPDATE pending_actions SET state = 'done';
             DELETE FROM snoozes;
             UPDATE messages SET is_starred = 0;
             UPDATE threads SET starred_count = 0;
             UPDATE messages SET folder_id = 3 WHERE folder_id IN (4, 5, 6);
             UPDATE messages SET folder_id = 11 WHERE folder_id IN (14, 15);
             UPDATE message_folders SET folder_id = 17 WHERE folder_id IN (14, 15);",
        )
        .unwrap();
        let held = compare(&conn);
        assert!(
            held.chunks(6)
                .all(|views| views == [false, false, false, false, false, true]),
            "only Archive holds mail now: {held:?}"
        );

        // And the archives into another folder, or out of their label.
        conn.execute_batch(
            "UPDATE messages SET folder_id = 8 WHERE folder_id = 3;
             DELETE FROM message_folders WHERE folder_id = 17;",
        )
        .unwrap();
        assert!(
            compare(&conn).into_iter().all(|holds| !holds),
            "every mailbox is empty now"
        );

        // Mail in a server's Scheduled mailbox, as another app scheduled it,
        // fills Scheduled with no send of this device's.
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role)
             VALUES (18, 1, 'Scheduled', 'scheduled');
             UPDATE messages SET folder_id = 18, is_draft = 1
             WHERE id = (SELECT MIN(id) FROM messages WHERE account_id = 1);",
        )
        .unwrap();
        // Account 1's Scheduled, of six mailboxes of two accounts, in each
        // grouping.
        let scheduled = (0..24).map(|answer| answer % 12 == 2).collect::<Vec<_>>();
        assert_eq!(compare(&conn), scheduled);

        // A conversation with a message back in the Inbox isn't in Archive,
        // but its archived message is.
        let archives = |conn: &Connection| {
            let held = compare(conn);
            held.into_iter().skip(5).step_by(6).collect::<Vec<_>>()
        };
        conn.execute_batch(
            "INSERT INTO threads (id, account_id, subject_norm) VALUES (900, 1, 's');
             INSERT INTO messages (thread_id, account_id, folder_id, subject, from_addr, date)
             VALUES (900, 1, 3, 's', 'a@b.c', 1), (900, 1, 1, 's', 'a@b.c', 2);",
        )
        .unwrap();
        crate::db::repo::threads::recompute(&conn, 900).unwrap();
        assert_eq!(archives(&conn), [false, false, true, false]);

        // Mail archived by date is in Archive too.
        conn.execute_batch(
            "UPDATE accounts SET settings_json = json_set(settings_json, '$.archivedByDate', 1)
             WHERE id = 1;
             INSERT INTO folders (id, account_id, path, parent_id) VALUES (19, 1, 'Archive/2026', 3);
             UPDATE messages SET folder_id = 19 WHERE thread_id = 900;",
        )
        .unwrap();
        assert_eq!(archives(&conn), [true, false, true, false]);
    }

    /// An Archive with no mail here holds what is only on the server, by
    /// either of the numbers a check keeps. Trash and Spam go by what is here,
    /// as their lists do.
    #[test]
    fn an_archive_holds_the_mail_that_is_only_on_the_server() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "UPDATE accounts SET settings_json = json_set(settings_json, '$.archivedByDate', 1);
             INSERT INTO folders (id, account_id, path, role, parent_id) VALUES
             (11, 1, 'Trash', 'trash', NULL), (12, 1, 'Junk', 'spam', NULL),
             (13, 1, 'Archive', 'archive', NULL), (14, 1, 'Archive/2024', NULL, 13),
             (15, 1, 'Projects', NULL, NULL);",
        )
        .unwrap();
        let held = |column: &str, folder: i64, count: i64| {
            conn.execute_batch(&format!(
                "UPDATE folders SET server_messages = 0, server_only_unseen = 0;
                 UPDATE folders SET {column} = {count} WHERE id = {folder};"
            ))
            .unwrap();
            [MailGrouping::Conversations, MailGrouping::Messages].map(|grouping| {
                let badges = mailbox_badge_counts(&conn, grouping).unwrap();
                let non_empty = badges[0].non_empty;
                (non_empty.archive, non_empty.trash, non_empty.spam)
            })
        };
        for column in ["server_messages", "server_only_unseen"] {
            assert_eq!(held(column, 13, 0), [(false, false, false); 2], "{column}");
            for archive in [13, 14] {
                assert_eq!(
                    held(column, archive, 3),
                    [(true, false, false); 2],
                    "{column} of folder {archive}"
                );
            }
            for other in [11, 12, 15] {
                assert_eq!(
                    held(column, other, 3),
                    [(false, false, false); 2],
                    "{column} of folder {other}"
                );
            }
        }
    }

    #[test]
    fn mailboxes_hold_mail_by_index_lookups() {
        let conn = varied_mailbox();
        conn.execute_batch("ANALYZE").unwrap();
        for messages in [false, true] {
            let sql = with_ids(&conn, non_empty_sql(messages)).unwrap();
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n");
            // Starred reads only the starred conversations, and Spam, Trash
            // and Archive a folder's first messages. Only the small tables are
            // read through: the accounts, their folders, and the few snoozes
            // and actions. The Inboxes are looked for once and not for each
            // conversation.
            assert!(plan.contains("idx_threads_starred"), "{plan}");
            assert!(!plan.contains("CORRELATED LIST SUBQUERY"), "{plan}");
            for line in plan.lines() {
                let scanned = line
                    .strip_prefix("SCAN ")
                    .and_then(|scan| scan.split_whitespace().next());
                assert!(
                    scanned.is_none_or(|table| ["a", "f", "s", "pa"].contains(&table)),
                    "{line} in\n{plan}"
                );
            }
        }
    }

    /// An empty Trash, Spam, Scheduled or Archive is found out in a few steps, not by
    /// going through all the mail there is.
    #[test]
    fn an_empty_mailbox_does_not_read_the_other_mail() {
        let conn = crate::db::testutil::conn();
        crate::db::testutil::seed_account(&conn);
        conn.execute_batch(
            "INSERT INTO folders (id, account_id, path, role) VALUES
             (11, 1, 'Trash', 'trash'), (12, 1, 'Junk', 'spam'), (13, 1, 'Later', 'scheduled'),
             (14, 1, 'Archive', 'archive');
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000)
             INSERT INTO threads (id, account_id, subject_norm) SELECT i, 1, 'plans' FROM n;
             INSERT INTO messages (id, thread_id, account_id, folder_id, subject, from_addr, date)
             SELECT id, id, 1, 1, 'Plans', 'a@b.c', id FROM threads;",
        )
        .unwrap();
        for analyzed in [false, true] {
            if analyzed {
                conn.execute_batch("ANALYZE").unwrap();
            }
            let sql = with_ids(&conn, non_empty_sql(false)).unwrap();
            let mut statement = conn.prepare(&sql).unwrap();
            let held = statement
                .query_row([], |row| {
                    Ok([2, 3, 4, 5, 6].map(|at| row.get::<_, bool>(at).unwrap()))
                })
                .unwrap();
            assert_eq!(held, [false; 5]);
            let steps = statement.get_status(rusqlite::StatementStatus::VmStep);
            assert!(steps < 1_000, "{steps} steps, analyzed: {analyzed}");
        }
    }

    fn folders_of(badges: &MailboxBadgeCounts, folder: i64) -> i64 {
        badges
            .folders
            .iter()
            .find(|(id, _)| *id == folder)
            .map_or(0, |(_, count)| *count)
    }

    fn labels_of(badges: &MailboxBadgeCounts, label: i64) -> i64 {
        badges
            .labels
            .iter()
            .find(|(id, _)| *id == label)
            .map_or(0, |(_, count)| *count)
    }

    #[test]
    fn badges_read_only_the_unread_mail() {
        let conn = varied_mailbox();
        for analyzed in [false, true] {
            if analyzed {
                conn.execute_batch("ANALYZE").unwrap();
            }
            let plan = badge_query_plan(&conn, MailGrouping::Conversations)
                .unwrap()
                .join("\n");
            assert!(
                plan.contains("SCAN t USING INDEX idx_threads_unread"),
                "{plan}"
            );
            let plan = badge_query_plan(&conn, MailGrouping::Messages)
                .unwrap()
                .join("\n");
            assert!(
                plan.contains("SCAN m USING COVERING INDEX idx_messages_unread"),
                "{plan}"
            );
            // Which conversations Starred lists comes from the starred
            // conversations' own index, and a lookup into each one's mail.
            // The folders are few, and read once, as is the tree of those
            // inside Spam and Trash.
            let plan = conn
                .prepare(&format!(
                    "EXPLAIN QUERY PLAN {}",
                    starred_conversations_sql()
                ))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n");
            assert!(plan.contains("idx_threads_starred"), "{plan}");
            assert!(!plan.contains("CORRELATED LIST SUBQUERY"), "{plan}");
            for line in plan.lines() {
                let scanned = line
                    .strip_prefix("SCAN ")
                    .and_then(|scan| scan.split_whitespace().next());
                assert!(
                    scanned.is_none_or(|table| ["t", "f", "tree"].contains(&table)),
                    "{line} in\n{plan}"
                );
            }
        }
    }

    #[test]
    fn drafts_are_counted_from_the_drafts_folders() {
        let conn = test_db();
        for messages in [false, true] {
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {}", drafts_sql(messages)))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap()
                .join("\n");
            assert!(plan.contains("SCAN f"), "{plan}");
            assert!(!plan.contains("SCAN m"), "{plan}");
        }
    }

    #[test]
    fn jmap_unread_and_non_empty_counts_follow_folder_memberships_once() {
        let conn = test_db();
        conn.execute_batch(
            "UPDATE accounts SET provider = 'generic', mail_protocol = 'jmap' WHERE id = 1;
             INSERT INTO folders (id, account_id, path, role) VALUES
                 (2, 1, 'Spam', 'spam'),
                 (3, 1, 'Project', NULL);",
        )
        .unwrap();
        seed_thread(&conn, 1, 1, false);
        conn.execute_batch(
            "UPDATE messages SET folder_id = 3, is_starred = 1 WHERE thread_id = 1;
             UPDATE threads SET starred_count = 1 WHERE id = 1;
             INSERT INTO message_folders (message_id, folder_id) VALUES
                 (1, 2),
                 (1, 3);",
        )
        .unwrap();

        for grouping in [MailGrouping::Conversations, MailGrouping::Messages] {
            let badges = &mailbox_badge_counts(&conn, grouping).unwrap()[0];
            assert_eq!(badges.spam, 1);
            assert_eq!(badges.starred, 0);
            assert_eq!(folders_of(badges, 2), 1);
            assert_eq!(folders_of(badges, 3), 1);
            assert!(badges.non_empty.spam);
            assert!(!badges.non_empty.starred);
        }
    }
}
