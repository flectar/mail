//! The conversations whose messages the mail list shows below their row.

use super::*;
use crate::mail::OpenedRow;
use crate::ui_dispatch::{UiSender, UiWake, bounded_ui_channel};

/// What the list calls an opened message, apart from any conversation's row:
/// below -1, which stands for no row.
pub(super) fn row_id(message_id: i32) -> i32 {
    -1 - message_id
}

/// The conversations the list shows opened, by their rows.
#[derive(Clone, Default)]
pub(super) struct OpenedThreads {
    /// Their messages, oldest first. None while they are read.
    threads: HashMap<i32, Option<Vec<MailMessage>>>,
    /// The opened message that is marked: its conversation's row and its id.
    pub marked: Option<(i32, i32)>,
}

/// What was read of a conversation the user opened.
type Read = (i32, Result<Vec<MailMessage>, String>);

/// Where what was read of a conversation goes, and what reads it.
pub(super) struct Reads {
    updates: UiSender<Read>,
    runtime: tokio::runtime::Handle,
}

impl OpenedThreads {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Whether the conversation of that row is opened or about to be.
    #[cfg(test)]
    pub(super) fn opens(&self, row: i32) -> bool {
        self.threads.contains_key(&row)
    }

    /// The messages below the conversation's row, once they are read.
    pub(super) fn messages(&self, row: i32) -> Option<&[MailMessage]> {
        self.threads.get(&row)?.as_deref()
    }

    /// The opened message that the list calls `id`.
    fn message(&self, id: i32) -> Option<&MailMessage> {
        if id >= -1 {
            return None;
        }
        let mut opened = self.threads.values().flatten().flatten();
        opened.find(|message| message.id == id)
    }

    /// The conversation's row and the message that the list calls `id`.
    pub(super) fn place(&self, id: i32) -> Option<(i32, i32)> {
        if id >= -1 {
            return None;
        }
        self.threads.iter().find_map(|(row, messages)| {
            let messages = messages.as_deref()?;
            let found = messages.iter().any(|message| message.id == id);
            found.then_some((*row, row_id(id)))
        })
    }

    /// Takes the messages of a conversation that is still to be opened. One
    /// with a single message left is a row like any other.
    fn take(&mut self, row: i32, messages: Vec<MailMessage>) {
        if messages.len() < 2 {
            self.threads.remove(&row);
        } else if let Some(opened) = self.threads.get_mut(&row) {
            *opened = Some(messages);
        }
    }

    /// Takes what a refresh of the list read, and closes the conversations
    /// that `rows` no longer have.
    pub(super) fn refresh(&mut self, read: Vec<(i32, Vec<MailMessage>)>, rows: &[MailMessage]) {
        if self.threads.is_empty() {
            return;
        }
        for (row, messages) in read {
            self.take(row, messages);
        }
        let opens = |id: i32| rows.iter().any(|row| row.id == id && row.message_count > 1);
        self.threads.retain(|row, _| opens(*row));
    }

    /// The opened conversations, for a refresh of the list to read again.
    pub(super) fn to_read(&self, rows: &[MailMessage]) -> Vec<OpenedRow> {
        if self.threads.is_empty() {
            return Vec::new();
        }
        let opened = rows.iter().filter(|row| self.threads.contains_key(&row.id));
        opened.filter_map(OpenedRow::of).collect()
    }
}

impl InboxState {
    /// The row that the list calls `id`: a conversation's, a message's, or an
    /// opened message's.
    pub(super) fn listed_row(&self, id: i32) -> Option<&MailMessage> {
        if id < -1 {
            return self.opened_threads.message(id);
        }
        self.messages.iter().find(|row| row.id == id)
    }

    /// The row of the conversation that the row `id` is, or belongs to.
    pub(super) fn conversation_row(&self, id: i32) -> Option<&MailMessage> {
        let place = self.opened_threads.place(id);
        self.listed_row(place.map_or(id, |(row, _)| row))
    }

    /// What the reader's actions take: the opened message marked in the
    /// list, or else what the reader shows.
    pub(super) fn marked_row(&self) -> Option<&MailMessage> {
        self.marked_message().or_else(|| selected_row(self))
    }

    /// The opened message marked in the list, while the reader shows its
    /// conversation.
    pub(super) fn marked_message(&self) -> Option<&MailMessage> {
        let (row, message) = self.opened_threads.marked?;
        (self.selected_id == Some(row))
            .then(|| self.listed_row(row_id(message)))
            .flatten()
    }

    /// Marks the message that the reader shows when the marked one is gone,
    /// or the conversation when the list doesn't show that either. The list is
    /// often read again before the reader, whose message decides then.
    pub(super) fn keep_marked(&mut self) {
        let Some((row, message)) = self.opened_threads.marked else {
            return;
        };
        if self.listed_row(row_id(message)).is_some() {
            return;
        }
        let shown = (self.conversation_owner_id == Some(row))
            .then(|| {
                self.conversation_messages
                    .get(self.conversation_selected_index)
            })
            .flatten()
            .map(|message| message.id);
        if shown == Some(message) && self.opened_threads.messages(row).is_some() {
            return;
        }
        self.opened_threads.marked = shown
            .filter(|message| self.listed_row(row_id(*message)).is_some())
            .map(|message| (row, message));
    }
}

/// Has the mail workers read what the user opens in the list, and shows it.
pub(super) fn register(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let (sender, mut results) = bounded_ui_channel();
    let updates = UiSender::new(
        sender,
        UiWake::new(app.as_weak(), |app| app.invoke_drain_opened_threads()),
    );
    state.borrow_mut().opened_reads = Some(Reads {
        updates,
        runtime: runtime.clone(),
    });
    let (weak, inbox, handle) = (app.as_weak(), Rc::clone(state), runtime.clone());
    app.on_drain_opened_threads(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        while let Ok((row, read)) = results.try_recv() {
            inbox
                .borrow_mut()
                .opened_threads
                .take(row, read.unwrap_or_default());
            refresh_rows_only(&app, &inbox, &handle);
        }
    });
    let (weak, inbox, handle) = (app.as_weak(), Rc::clone(state), runtime.clone());
    app.on_toggle_thread_expanded(move |row| {
        if let Some(app) = weak.upgrade() {
            toggle(&app, &inbox, &handle, row);
        }
    });
}

/// Tells the list how many messages it shows opened, and the reader's star
/// whether the marked one has one. The reader has its conversation's.
pub(super) fn show(app: &AppWindow, state: &InboxState) {
    let opened = match state.opened_threads.threads.is_empty() {
        true => 0,
        false => {
            let entries = state.mail_list_entries.iter();
            entries.filter(|entry| entry.is_thread_child).count()
        }
    };
    app.global::<MailListNavigation>()
        .set_opened_messages(i32::try_from(opened).unwrap_or(i32::MAX));
    if let Some(marked) = state.marked_message() {
        app.global::<ReaderUi>()
            .set_selected_starred(marked.starred);
    }
}

/// Opens the conversation of row `id` in the list, or closes it.
fn toggle(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    id: i32,
) {
    {
        let mut state = state.borrow_mut();
        if state.opened_threads.threads.remove(&id).is_none() {
            let row = state.listed_row(id).and_then(OpenedRow::of);
            if let Some((row, core)) = row.zip(state.core.clone())
                && let Some(reads) = state.opened_reads.as_ref()
            {
                let updates = reads.updates.clone();
                reads.runtime.spawn(async move {
                    let read = core.read_opened(&row).await;
                    let _ = updates.send((id, read)).await;
                });
                state.opened_threads.threads.insert(id, None);
            }
            return;
        }
        state.keep_marked();
    }
    refresh_rows_only(app, state, runtime);
}

/// Opens the conversation of row `row` in the reader, at its message
/// `message`, which the list marks.
pub(super) fn select(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    (row, message): (i32, i32),
) -> Result<(), String> {
    let shown = {
        let mut state = state.borrow_mut();
        state.opened_threads.marked = Some((row, message));
        let at = (state.conversation_owner_id == Some(row))
            .then(|| {
                let mut messages = state.conversation_messages.iter();
                messages.position(|shown| shown.id == message)
            })
            .flatten();
        match at {
            Some(at) if state.selected_id == Some(row) && !state.preview_closed => Some(at),
            Some(at) => {
                state.conversation_selected_index = at;
                None
            }
            None => {
                state.restore_thread_message = Some((row, message));
                None
            }
        }
    };
    match shown {
        Some(at) if state.borrow().conversation_selected_index == at => {
            refresh_rows_only(app, state, runtime);
            Ok(())
        }
        Some(at) => {
            select_thread_message(app, state, runtime, i32::try_from(at).unwrap_or(i32::MAX))
        }
        None => select_message(app, state, runtime, row),
    }
}

/// The opened messages that an action took from the list.
pub(super) struct Taken {
    /// The rows of their conversations.
    conversations: Vec<i32>,
    /// The marked one, and the rows that the list showed below and above it,
    /// the nearest first.
    marked: Option<(i32, Vec<i32>, Vec<i32>)>,
}

/// The opened messages among the rows `ids`, which an action took, before the
/// list is without them.
pub(super) fn taken(state: &InboxState, ids: &[i32]) -> Taken {
    let places = ids.iter().filter_map(|id| state.opened_threads.place(*id));
    let conversations = places.map(|(row, _)| row).collect::<Vec<_>>();
    let marked = state
        .marked_message()
        .map(|message| message.id)
        .filter(|id| ids.contains(id));
    let marked = marked.and_then(|marked| {
        let rows = state.mail_list_entries.iter().filter(|row| !row.is_header);
        let mut above = rows.map(|row| row.email.id).collect::<Vec<_>>();
        let at = above.iter().position(|id| *id == marked)?;
        let below = above.split_off(at + 1);
        above.pop();
        above.reverse();
        Some((state.selected_id?, below, above))
    });
    Taken {
        conversations,
        marked,
    }
}

impl Taken {
    /// Whether one of them was of the conversation of row `row`.
    pub(super) fn from(&self, row: i32) -> bool {
        self.conversations.contains(&row)
    }

    /// Opens the row after the marked message, which is gone while its
    /// conversation stays opened in the list. The user's choice to go back to
    /// the list opens none.
    pub(super) fn go_on(
        self,
        app: &AppWindow,
        state: &Rc<RefCell<InboxState>>,
        runtime: &tokio::runtime::Handle,
    ) {
        let Some((row, below, above)) = self.marked else {
            return;
        };
        let (next, below, above) = {
            let state = state.borrow();
            if state.opened_threads.messages(row).is_none() {
                return;
            }
            let listed = |ids: Vec<i32>| ids.into_iter().find(|id| state.listed_row(*id).is_some());
            let (below, above) = (listed(below), listed(above));
            (below.or(above), below, above)
        };
        if app.global::<AfterRemoval>().get_choice() == "list" {
            {
                let mut state = state.borrow_mut();
                state.opened_threads.marked = None;
                state.selected_id = None;
                state.preview_closed = true;
            }
            if let Err(error) = render_current(app, state, runtime) {
                tracing::warn!(%error, "the list could not be shown");
            }
            app.invoke_return_to_mail_list(below.unwrap_or(-1), above.unwrap_or(-1));
            return;
        }
        let Some(next) = next else {
            return;
        };
        let place = state.borrow().opened_threads.place(next);
        let opened = match place {
            Some(place) => select(app, state, runtime, place),
            None => {
                state.borrow_mut().opened_threads.marked = None;
                select_message(app, state, runtime, next)
            }
        };
        match opened {
            Ok(()) if mail_shows(app) => app.invoke_mark_opened(next),
            Ok(()) => {}
            Err(error) => tracing::warn!(%error, "the next message could not be opened"),
        }
    }
}

/// The rows of the opened messages by their conversation's row, in the order
/// of the list.
pub(super) fn rows(state: &InboxState, visible: &[&MailMessage]) -> HashMap<i32, Vec<EmailRow>> {
    let mut opened = HashMap::new();
    if state.opened_threads.threads.is_empty() {
        return opened;
    }
    for conversation in visible {
        let Some(messages) = state.opened_threads.messages(conversation.id) else {
            continue;
        };
        let messages: Vec<&MailMessage> = match state.list_order {
            ListOrder::NewestFirst => messages.iter().rev().collect(),
            ListOrder::OldestFirst => messages.iter().collect(),
        };
        let rows = make_rows(
            &messages,
            None,
            &HashSet::new(),
            &state.favicon_icons,
            &state.labels,
            &state.account_presentation,
        );
        opened.insert(conversation.id, rows);
    }
    opened
}

/// The opened messages among `visible`, whose senders' icons the list shows.
pub(super) fn messages<'a>(
    state: &'a InboxState,
    visible: &'a [&MailMessage],
) -> impl Iterator<Item = &'a MailMessage> {
    visible
        .iter()
        .filter_map(|row| state.opened_threads.messages(row.id))
        .flatten()
}
