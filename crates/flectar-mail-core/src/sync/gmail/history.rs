//! What changed on Gmail since the last check, from its history.
//!
//! The history tells of every change to a message, made here or elsewhere,
//! with the labels it got and lost. So mail that was read, moved or deleted
//! is filed without asking for its conversation, which costs as much of the
//! quota as twenty pages of the history. New mail and drafts need more than
//! their labels, so their conversations are read.

use super::changes::{change_labels, waiting_on};
use super::filing::LabelMap;
use super::*;
use crate::queue::batch::in_parts;
use std::collections::btree_map::Entry;

/// Pages read before what they tell is filed. What the user does here goes
/// out between passes, so a page can tell of a message as it was before, and
/// a later one of that change. Read together, the last change counts.
pub(super) const PAGES_TOGETHER: usize = 20;

/// What the history tells, up to where it was read.
#[derive(Debug, Default)]
pub(super) struct History {
    conversations: BTreeMap<String, Conversation>,
    /// Where it goes on, when there is more.
    pub(super) next_page_token: Option<String>,
    /// Where the next check begins, when there isn't.
    pub(super) completed_history_id: Option<String>,
}

/// What changed in a conversation.
#[derive(Debug, Default)]
struct Conversation {
    /// The messages that came in: new mail, sent mail and drafts.
    added: Vec<String>,
    /// The history names one of its messages, but not what changed.
    untold: bool,
    changed: BTreeMap<String, Change>,
}

#[derive(Debug)]
enum Change {
    /// The message was deleted for good.
    Deleted,
    Relabeled(Relabeled),
}

/// How a message's labels changed.
#[derive(Debug, Default)]
struct Relabeled {
    /// The labels that changed, on or off.
    changed: Labels,
    /// All its labels, when the history gave them.
    all: Option<BTreeSet<String>>,
    /// The last change came without them.
    unlisted: bool,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Page {
    history: Vec<Record>,
    history_id: Option<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    messages: Vec<Message>,
    messages_added: Vec<Changed>,
    messages_deleted: Vec<Changed>,
    labels_added: Vec<Changed>,
    labels_removed: Vec<Changed>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Changed {
    message: Message,
    label_ids: Vec<String>,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Message {
    id: String,
    thread_id: String,
    /// Gmail gives the labels a message has after the change, and leaves the
    /// list out when it has none. Its reference only promises the two ids.
    label_ids: Option<Vec<String>>,
}

impl History {
    /// Reads the history of the mailbox API at `base` from `history_id` on,
    /// or from its page `page_token`.
    pub(super) async fn read(
        api: &GmailApi,
        base: &str,
        history_id: &str,
        page_token: Option<&str>,
    ) -> Result<Self> {
        let mut history = Self::default();
        let mut token = page_token.map(str::to_owned);
        for _ in 0..PAGES_TOGETHER {
            let mut url = format!(
                "{base}/history?startHistoryId={}&maxResults={HISTORY_PAGE_SIZE}",
                urlencode(history_id)
            );
            if let Some(token) = &token {
                url.push_str("&pageToken=");
                url.push_str(&urlencode(token));
            }
            let page = api.get_json(&url, cost::HISTORY_LIST).await?;
            history.add(page, history_id)?;
            if history.next_page_token.is_none()
                || history.conversations.len() >= MAX_HISTORY_THREADS_PER_PAGE
            {
                break;
            }
            if history.next_page_token == token {
                return Err(CoreError::Network(
                    "Gmail history pagination cursor did not advance".into(),
                ));
            }
            token.clone_from(&history.next_page_token);
        }
        Ok(history)
    }

    /// Adds the next page. `history_id` is where the history was asked from.
    fn add(&mut self, page: Value, history_id: &str) -> Result<()> {
        self.next_page_token = gmail_page_token(&page)?;
        let page = serde_json::from_value::<Page>(page)?;
        let limit = self.conversations.len() + MAX_HISTORY_THREADS_PER_PAGE;
        for record in page.history {
            self.add_record(record, limit)?;
        }
        if self.next_page_token.is_none() {
            let reached = page.history_id.unwrap_or_else(|| history_id.to_owned());
            if reached.len() > MAX_GMAIL_PAGE_TOKEN_BYTES {
                return Err(CoreError::Network(
                    "Gmail returned an oversized history cursor".into(),
                ));
            }
            self.completed_history_id = Some(reached);
        }
        Ok(())
    }

    fn add_record(&mut self, record: Record, limit: usize) -> Result<()> {
        // Google recommends the fields for a kind of change over `messages`,
        // which repeats what they name.
        let mut told = HashSet::new();
        for Changed { message, .. } in record.messages_added {
            told.insert(message.id.clone());
            let added = &mut self.conversation(message.thread_id, limit)?.added;
            if !added.contains(&message.id) {
                added.push(message.id);
            }
        }
        // A record can turn some labels of a message on and others off.
        let mut relabeled = BTreeMap::<(String, String), (Labels, Option<Vec<String>>)>::new();
        for (changes, on) in [(record.labels_removed, false), (record.labels_added, true)] {
            for Changed { message, label_ids } in changes {
                told.insert(message.id.clone());
                let (changed, all) = relabeled
                    .entry((message.thread_id, message.id))
                    .or_default();
                changed.extend(label_ids.into_iter().map(|label| (label, on)));
                *all = message.label_ids.or(all.take());
            }
        }
        for ((conversation, message), (labels, all)) in relabeled {
            let changed = &mut self.conversation(conversation, limit)?.changed;
            let change = changed
                .entry(message)
                .or_insert_with(|| Change::Relabeled(Relabeled::default()));
            if let Change::Relabeled(relabeled) = change {
                relabeled.add(labels, all);
            }
        }
        for Changed { message, .. } in record.messages_deleted {
            told.insert(message.id.clone());
            let conversation = self.conversation(message.thread_id, limit)?;
            conversation.added.retain(|added| *added != message.id);
            conversation.changed.insert(message.id, Change::Deleted);
        }
        for message in record.messages {
            if !told.contains(&message.id) {
                self.conversation(message.thread_id, limit)?.untold = true;
            }
        }
        Ok(())
    }

    fn conversation(&mut self, id: String, limit: usize) -> Result<&mut Conversation> {
        let known = self.conversations.len();
        match self.conversations.entry(id) {
            Entry::Vacant(_) if known >= limit => Err(CoreError::Network(format!(
                "Gmail history returned more than {MAX_HISTORY_THREADS_PER_PAGE} threads"
            ))),
            entry => Ok(entry.or_default()),
        }
    }

    /// Files the changes, which can be done twice. `bounded` says that the
    /// account downloads only mail from some time on.
    pub(super) async fn file(
        &mut self,
        ctx: &SyncCtx,
        account_id: i64,
        bounded: bool,
    ) -> Result<Filed> {
        let mut filed = Filed::default();
        let conversations = Vec::from_iter(std::mem::take(&mut self.conversations));
        for some in in_parts(conversations, crate::CHANGES_AT_ONCE) {
            let next = ctx
                .db
                .write(move |conn| file_some(conn, account_id, bounded, some))
                .await?;
            filed.changed.extend(next.changed);
            filed.to_read.extend(next.to_read);
            ctx.detach_calendar_message_links(next.deleted).await?;
        }
        Ok(filed)
    }
}

impl Relabeled {
    fn add(&mut self, changed: Labels, all: Option<Vec<String>>) {
        self.unlisted = all.is_none();
        if let Some(all) = all {
            self.all = Some(all.into_iter().collect());
        }
        if let Some(all) = &mut self.all {
            change_labels(all, &changed);
        }
        self.changed.extend(changed);
    }

    /// All the labels of the message now, or None when the history doesn't
    /// tell. `here` gives those it has here.
    fn now(
        &self,
        here: impl FnOnce() -> Result<BTreeSet<String>>,
    ) -> Result<Option<BTreeSet<String>>> {
        let labels = if let Some(all) = &self.all {
            all.clone()
        } else {
            let mut labels = here()?;
            change_labels(&mut labels, &self.changed);
            labels
        };
        // Without a list, the message has no labels left or Gmail gave none.
        Ok((!self.unlisted || labels.is_empty()).then_some(labels))
    }
}

/// What filing the changes came to.
#[derive(Debug, Default)]
pub(super) struct Filed {
    /// The conversations that are different here now.
    pub(super) changed: Vec<i64>,
    /// Those still to read, by their ids on Gmail, with the messages that
    /// came in.
    pub(super) to_read: BTreeMap<String, Vec<String>>,
    /// Messages deleted here, whose calendar links need detaching.
    deleted: Vec<i64>,
}

fn file_some(
    conn: &mut rusqlite::Connection,
    account_id: i64,
    bounded: bool,
    conversations: Vec<(String, Conversation)>,
) -> Result<Filed> {
    let tx = conn.transaction()?;
    let map = LabelMap::load(&tx, account_id)?;
    let mut filed = Filed::default();
    for (id, conversation) in conversations {
        match file_conversation(
            &tx,
            account_id,
            bounded,
            &map,
            &id,
            &conversation,
            &mut filed.deleted,
        )? {
            Outcome::Same => {}
            Outcome::Changed(thread_id) => filed.changed.push(thread_id),
            Outcome::ToRead => {
                filed.to_read.insert(id, conversation.added);
            }
        }
    }
    refresh_threads(&tx, &repo::settings::get(&tx)?, &filed.changed)?;
    tx.commit()?;
    Ok(filed)
}

enum Outcome {
    /// It is here as it is on Gmail, as after a change made here.
    Same,
    /// The conversation here is different now.
    Changed(i64),
    /// The history doesn't tell enough.
    ToRead,
}

fn file_conversation(
    conn: &rusqlite::Connection,
    account_id: i64,
    bounded: bool,
    map: &LabelMap,
    id: &str,
    conversation: &Conversation,
    deleted: &mut Vec<i64>,
) -> Result<Outcome> {
    if conversation.untold || !conversation.added.is_empty() {
        return Ok(Outcome::ToRead);
    }
    let Some(thread_id) = repo::threads::by_gm_thrid(conn, account_id, id)? else {
        // An account that isn't to download all mail doesn't have what is
        // older, and a change of its labels is no reason to.
        let deleted = |change: &Change| matches!(change, Change::Deleted);
        return Ok(if bounded || conversation.changed.values().all(deleted) {
            Outcome::Same
        } else {
            Outcome::ToRead
        });
    };
    let mut to_file = Vec::new();
    for (message, change) in &conversation.changed {
        let here = conn
            .prepare_cached(
                "SELECT id, is_read, is_starred, is_draft OR thread_id IS NOT ?3
                 FROM messages WHERE account_id = ?1 AND gm_msgid = ?2",
            )?
            .query_row(params![account_id, message, thread_id], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            })
            .optional()?;
        let labels = match (here, change) {
            (None, Change::Deleted) => continue,
            (None, _) | (Some((.., true)), _) => return Ok(Outcome::ToRead),
            (Some(_), Change::Deleted) => None,
            (Some((id, is_read, is_starred, _)), Change::Relabeled(relabeled)) => {
                let labels = relabeled.now(|| {
                    let mut labels = repo::gmail::labels_of_message(conn, account_id, id)?;
                    labels.extend((!is_read).then(|| "UNREAD".to_owned()));
                    labels.extend(is_starred.then(|| "STARRED".to_owned()));
                    Ok(labels)
                })?;
                match labels {
                    Some(labels) if !labels.contains("DRAFT") => Some(labels),
                    _ => return Ok(Outcome::ToRead),
                }
            }
        };
        to_file.extend(here.map(|(id, ..)| (id, labels)));
    }
    let mut changed = false;
    for (message_id, labels) in to_file {
        let Some(mut labels) = labels else {
            repo::messages::delete(conn, message_id)?;
            deleted.push(message_id);
            changed = true;
            continue;
        };
        // What the user did here and Gmail hasn't heard of yet counts.
        change_labels(&mut labels, &waiting_on(conn, account_id, message_id)?);
        changed |= map.file(conn, message_id, &labels)?;
        changed |=
            conn.prepare_cached(
                "UPDATE messages SET is_read = ?2, is_starred = ?3, folder_id = ?4
                 WHERE id = ?1 AND (is_read, is_starred, folder_id) IS NOT (?2, ?3, ?4)",
            )?
            .execute(params![
                message_id,
                !labels.contains("UNREAD"),
                labels.contains("STARRED"),
                map.home(&labels),
            ])? > 0;
    }
    Ok(if changed {
        Outcome::Changed(thread_id)
    } else {
        Outcome::Same
    })
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod history_tests;
