//! The conversations of the rows next to the open one, read ahead so that
//! moving to one shows its body in the first frame (#1066).
//!
//! Without this, a newly selected row shows its list snippet first, and its
//! conversation comes from the database a frame or more later, so the reader
//! is laid out and painted twice. Only what is stored on this device is read
//! ahead: a body that isn't stored waits until its message is opened, and no
//! remote images are loaded, so a sender can't see a message as opened before
//! it is. The cache holds only the two rows next to the open one, and no
//! conversation over [`BUDGET`]. It loses a thread whenever the core reports
//! it changed, and a row opened from it is loaded again in the background as
//! before.

use crate::mail::{CoreMailSource, ListedFor, MailConversation, MailMessage};
use crate::renderer::render_timings_enabled;
use flectar_mail_core::tasks::SpawnTask as _;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// The most a conversation read ahead may hold, in bytes of text and HTML
/// with its inline images. A bigger one loads the usual way when opened.
const BUDGET: usize = 4 * 1024 * 1024;

struct Entry {
    row_id: i32,
    thread_id: Option<i64>,
    message_id: Option<i64>,
    /// The same conversation opens on another message from another list.
    listed_for: ListedFor,
    conversation: MailConversation,
}

#[derive(Default)]
struct Cache {
    entries: Vec<Entry>,
    /// Rows being read, with their thread and the token their result must
    /// still carry to be kept.
    in_flight: HashMap<i32, (Option<i64>, u64)>,
    /// Rows whose conversation was over [`BUDGET`], with their thread and
    /// message, so they aren't read again while they stay next to the open
    /// message.
    too_big: HashMap<i32, (Option<i64>, Option<i64>)>,
    next_token: u64,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Drops everything read ahead, as when no message is open.
pub(crate) fn clear() {
    CACHE.with_borrow_mut(|cache| {
        cache.entries.clear();
        cache.in_flight.clear();
        cache.too_big.clear();
    });
}

/// Drops what was read ahead for the threads the core reports changed, or
/// everything when all mail changed.
pub(crate) fn invalidate(changed_threads: &HashSet<i64>, all: bool) {
    if !all && changed_threads.is_empty() {
        return;
    }
    let keep = |thread: Option<i64>| {
        !all && thread.is_none_or(|thread| !changed_threads.contains(&thread))
    };
    CACHE.with_borrow_mut(|cache| {
        let before = cache.entries.len();
        cache.entries.retain(|entry| keep(entry.thread_id));
        // Reads under way for those threads may have seen the old state.
        cache.in_flight.retain(|_, (thread, _)| keep(*thread));
        cache.too_big.retain(|_, (thread, _)| keep(*thread));
        if render_timings_enabled() {
            eprintln!(
                "body prefetch invalidate all={all} threads={} dropped={}",
                changed_threads.len(),
                before - cache.entries.len()
            );
        }
    });
}

/// Every message read ahead, to change what was read of it when the core
/// reports no change of its thread, as whether its sender is blocked: a block
/// moves only Inbox mail. A read under way may have seen the old state, so
/// its result isn't kept.
pub(crate) fn each_message(f: &mut impl FnMut(&mut MailMessage)) {
    CACHE.with_borrow_mut(|cache| {
        cache
            .entries
            .iter_mut()
            .flat_map(|entry| entry.conversation.messages.iter_mut())
            .for_each(&mut *f);
        cache.in_flight.clear();
    });
}

/// The conversation read ahead for `row`, if it was read for the same
/// thread or message, and to open on the same. It leaves the cache.
pub(crate) fn take(row: &MailMessage) -> Option<MailConversation> {
    let found = take_row(row.id, row.thread_id, row.message_id, row.listed_for());
    if render_timings_enabled() {
        eprintln!(
            "body prefetch {} row={} thread={:?} message={:?}",
            if found.is_some() { "hit" } else { "miss" },
            row.id,
            row.thread_id,
            row.message_id
        );
    }
    found
}

fn take_row(
    row_id: i32,
    thread_id: Option<i64>,
    message_id: Option<i64>,
    listed_for: ListedFor,
) -> Option<MailConversation> {
    CACHE.with_borrow_mut(|cache| {
        let index = cache.entries.iter().position(|entry| entry.row_id == row_id)?;
        let entry = cache.entries.remove(index);
        (entry.thread_id == thread_id
            && entry.message_id == message_id
            && entry.listed_for == listed_for)
            .then_some(entry.conversation)
    })
}

/// Keeps what was read ahead for `rows`, the neighbours of the open message,
/// and drops the rest, so moving on leaves nothing behind.
fn keep_only(rows: &[MailMessage]) {
    let wanted = |row_id: i32| rows.iter().any(|row| row.id == row_id);
    CACHE.with_borrow_mut(|cache| {
        cache.entries.retain(|entry| wanted(entry.row_id));
        cache.in_flight.retain(|row_id, _| wanted(*row_id));
        cache.too_big.retain(|row_id, _| wanted(*row_id));
    });
}

/// The bytes a conversation holds in memory, near enough.
fn size(conversation: &MailConversation) -> usize {
    conversation
        .messages
        .iter()
        .map(|message| {
            message.html.as_ref().map_or(0, |page| page.short().len())
                + message.text.as_ref().map_or(0, String::len)
        })
        .sum()
}

/// Reads ahead the stored conversations of `rows`, the neighbours of the
/// open message, that are neither cached nor being read, and drops what was
/// read for any other row. Results arrive on the UI thread.
pub(crate) fn load(core: &CoreMailSource, runtime: &tokio::runtime::Handle, rows: Vec<MailMessage>) {
    keep_only(&rows);
    for row in rows {
        if row.thread_id.is_none() && row.message_id.is_none() {
            continue;
        }
        let Some(token) = start_read(&row) else {
            continue;
        };
        let core = core.clone();
        runtime.spawn_task(async move {
            let result = core
                .load_stored_conversation(&row, crate::mail::REPEATED_END_WAIT)
                .await;
            let _ = slint::invoke_from_event_loop(move || finish_read(&row, token, result));
        });
    }
}

/// Keeps the conversation read along with the list that `row` is in, for the
/// message to open with the list.
pub(crate) fn put(row: &MailMessage, conversation: MailConversation) {
    if size(&conversation) > BUDGET {
        return;
    }
    CACHE.with_borrow_mut(|cache| {
        cache.entries.retain(|entry| entry.row_id != row.id);
        cache.entries.push(Entry {
            row_id: row.id,
            thread_id: row.thread_id,
            message_id: row.message_id,
            listed_for: row.listed_for(),
            conversation,
        });
    });
}

/// Marks `row` as being read and gives the token its result must carry, or
/// `None` when it is cached, being read, or known to be over [`BUDGET`].
fn start_read(row: &MailMessage) -> Option<u64> {
    CACHE.with_borrow_mut(|cache| {
        if cache.in_flight.contains_key(&row.id)
            || cache.entries.iter().any(|entry| entry.row_id == row.id)
            || cache.too_big.get(&row.id) == Some(&(row.thread_id, row.message_id))
        {
            return None;
        }
        cache.next_token = cache.next_token.wrapping_add(1);
        cache
            .in_flight
            .insert(row.id, (row.thread_id, cache.next_token));
        Some(cache.next_token)
    })
}

/// Keeps what was read for `row`, if it's still wanted with `token`.
fn finish_read(row: &MailMessage, token: u64, result: Result<Option<MailConversation>, String>) {
    CACHE.with_borrow_mut(|cache| {
        if cache.in_flight.get(&row.id).map(|(_, t)| *t) != Some(token) {
            return;
        }
        cache.in_flight.remove(&row.id);
        let conversation = match result {
            Ok(Some(conversation)) => conversation,
            // Not stored yet: it loads the usual way when opened.
            Ok(None) => return,
            Err(error) => {
                if render_timings_enabled() {
                    tracing::warn!(%error, "body prefetch failed");
                }
                return;
            }
        };
        if render_timings_enabled() {
            eprintln!(
                "body prefetch loaded row={} messages={}",
                row.id,
                conversation.messages.len()
            );
        }
        if size(&conversation) > BUDGET {
            if render_timings_enabled() {
                eprintln!("body prefetch over budget row={}", row.id);
            }
            cache
                .too_big
                .insert(row.id, (row.thread_id, row.message_id));
            return;
        }
        cache.entries.push(Entry {
            row_id: row.id,
            thread_id: row.thread_id,
            message_id: row.message_id,
            listed_for: row.listed_for(),
            conversation,
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(row_id: i32, thread_id: i64) {
        CACHE.with_borrow_mut(|cache| {
            cache.entries.push(Entry {
                row_id,
                thread_id: Some(thread_id),
                message_id: None,
                listed_for: ListedFor::Mail,
                conversation: MailConversation {
                    messages: Vec::new(),
                    opens_on: 1,
                },
            })
        });
    }

    #[test]
    fn a_row_is_taken_once_and_only_for_the_thread_it_was_read_for() {
        keep(1, 10);
        assert!(
            take_row(1, Some(11), None, ListedFor::Mail).is_none(),
            "another thread under the same row"
        );
        keep(1, 10);
        assert!(take_row(1, Some(10), None, ListedFor::Mail).is_some());
        assert!(
            take_row(1, Some(10), None, ListedFor::Mail).is_none(),
            "taken once"
        );
    }

    fn row(id: i32) -> MailMessage {
        let mut row = crate::mail::fixture_messages().remove(0);
        row.id = id;
        row.thread_id = Some(i64::from(id) * 10);
        row
    }

    #[test]
    fn only_the_neighbours_of_the_open_message_are_kept() {
        clear();
        keep(1, 10);
        keep(2, 20);
        keep(3, 30);
        keep_only(&[row(2), row(4)]);
        assert!(take_row(1, Some(10), None, ListedFor::Mail).is_none());
        assert!(take_row(3, Some(30), None, ListedFor::Mail).is_none());
        assert!(take_row(2, Some(20), None, ListedFor::Mail).is_some());
        keep(5, 50);
        clear();
        assert!(take_row(5, Some(50), None, ListedFor::Mail).is_none());
    }

    /// A conversation over the budget isn't kept, and isn't read again while
    /// its row stays next to the open message and its thread is unchanged.
    #[test]
    fn a_conversation_over_the_budget_is_read_once() {
        let read_too_big = || {
            let token = start_read(&row(1)).unwrap();
            let mut message = row(1);
            message.html = Some("a".repeat(BUDGET + 1).into());
            let messages = vec![message];
            finish_read(
                &row(1),
                token,
                Ok(Some(MailConversation {
                    messages,
                    opens_on: 1,
                })),
            );
        };
        clear();
        read_too_big();
        assert!(
            CACHE.with_borrow(|cache| cache.entries.is_empty()),
            "not kept"
        );
        assert_eq!(start_read(&row(1)), None, "not read again");
        keep_only(&[row(2)]);
        assert!(start_read(&row(1)).is_some(), "read again once it's left");
        clear();
        read_too_big();
        invalidate(&HashSet::from([10]), false);
        assert!(
            start_read(&row(1)).is_some(),
            "read again once it's changed"
        );
        clear();
    }

    #[test]
    fn a_conversation_is_measured_by_what_it_holds() {
        let mut message = row(1);
        message.html = Some("a".repeat(10).into());
        message.text = Some("b".repeat(5));
        let conversation = MailConversation {
            messages: vec![message.clone(), message],
            opens_on: 1,
        };
        assert_eq!(size(&conversation), 30);
    }

    /// A sender's block changes no thread outside the Inbox, so it reaches
    /// what was read ahead this way, and a read under way isn't kept.
    #[test]
    fn a_change_to_each_message_reaches_what_was_read_ahead() {
        clear();
        let token = start_read(&row(1)).unwrap();
        let mut message = row(2);
        message.sender_blocked = false;
        CACHE.with_borrow_mut(|cache| {
            cache.entries.push(Entry {
                row_id: 2,
                thread_id: Some(20),
                message_id: None,
                listed_for: ListedFor::Mail,
                conversation: MailConversation {
                    messages: vec![message],
                    opens_on: 2,
                },
            })
        });
        each_message(&mut |message: &mut MailMessage| message.sender_blocked = true);
        let read = take_row(2, Some(20), None, ListedFor::Mail).unwrap();
        assert!(read.messages[0].sender_blocked);
        let messages = vec![row(1)];
        finish_read(
            &row(1),
            token,
            Ok(Some(MailConversation {
                messages,
                opens_on: 1,
            })),
        );
        assert!(
            CACHE.with_borrow(|cache| cache.entries.is_empty()),
            "read before the change"
        );
        clear();
    }

    #[test]
    fn a_changed_thread_drops_what_was_read_ahead_for_it() {
        keep(1, 10);
        keep(2, 20);
        invalidate(&HashSet::from([10]), false);
        assert!(take_row(1, Some(10), None, ListedFor::Mail).is_none());
        assert!(take_row(2, Some(20), None, ListedFor::Mail).is_some());
        keep(2, 20);
        invalidate(&HashSet::new(), true);
        assert!(take_row(2, Some(20), None, ListedFor::Mail).is_none());
    }
}
