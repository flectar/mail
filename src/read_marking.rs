//! Marking an opened message read (Settings → General → Mark messages as
//! read). It happens as the message opens, or once it has stayed open a
//! while, as Thunderbird, Evolution and Outlook offer. Opening another
//! message first, or marking one by hand, cancels the wait, so messages the
//! user only passes over stay unread.

use super::{InboxState, MailTarget};
use std::time::Duration;

/// Notes whether the row `id` opens at the message that a link names. Asked
/// before it opens, as that uses `restore_thread_message` up.
pub(super) fn opens(state: &mut InboxState, id: i32) {
    state.linked_message = state
        .linked_message
        .filter(|linked| linked.0 == id && state.restore_thread_message == Some(*linked));
}

/// What opening the row `id` marks read: its mail, or the one message that a
/// link names in a conversation. The conversation's other messages stay unread
/// then, as the user hasn't come to them.
pub(super) fn opened(state: &InboxState, id: i32) -> Option<MailTarget> {
    let row = state
        .listed_row(id)
        .filter(|row| row.unread && row.rights.mark_read)?;
    match state.linked_message.filter(|linked| linked.0 == id) {
        Some((_, message)) => Some(MailTarget::Message {
            id: message.into(),
            thread_id: row.thread_id?,
        }),
        None => MailTarget::of(row),
    }
}

/// The message the user went on to in a conversation that a link opened, and
/// what that marks read. Elsewhere the whole conversation counts as read
/// already.
pub(super) fn went_on(state: &InboxState) -> Option<(i32, MailTarget)> {
    let (conversation, _) = state.linked_message?;
    if state.conversation_owner_id != Some(conversation) {
        return None;
    }
    let row = state
        .messages
        .iter()
        .find(|row| row.id == conversation && row.rights.mark_read)?;
    let message = state
        .conversation_messages
        .get(state.conversation_selected_index)
        .filter(|message| message.unread)?;
    let target = MailTarget::Message {
        id: message.id.into(),
        thread_id: row.thread_id?,
    };
    Some((message.id, target))
}

/// The message the reader shows of a conversation.
pub(super) fn shown_message(state: &InboxState) -> Option<i32> {
    let shown = state
        .conversation_messages
        .get(state.conversation_selected_index)?;
    Some(shown.id)
}

thread_local! {
    /// The wait for the open message. Starting it again replaces the wait
    /// for the message before.
    static WAIT: slint::Timer = slint::Timer::default();
}

/// Run `mark` once `delay` has passed, unless [`cancel`] or another call
/// comes first.
pub(super) fn after(delay: Duration, mark: impl FnOnce() + 'static) {
    let mut mark = Some(mark);
    WAIT.with(|wait| {
        wait.start(slint::TimerMode::SingleShot, delay, move || {
            if let Some(mark) = mark.take() {
                mark();
            }
        });
    });
}

/// Stop the wait, if one runs.
pub(super) fn cancel() {
    WAIT.with(slint::Timer::stop);
}
