//! Mail list/detail projection, paging, avatars, and rendered-email bridge.

#[cfg(test)]
mod removal_tests;

use super::*;
use crate::mail::ListedFor;
use crate::mail_scope::{category_role, label_category, label_role};
use chrono::{Datelike, Timelike};
use flectar_mail_core::autolabel::Category;
use std::collections::BTreeSet;

pub(super) fn refresh_from_source(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    preserve_loaded_rows: bool,
    acted_on_ids: &[i32],
) -> Result<(), String> {
    let using_core = state.borrow().using_core;

    if using_core {
        return mail_work::refresh(app, state, runtime, preserve_loaded_rows, acted_on_ids);
    }

    render_current(app, state, runtime)
}

/// Show what the query finds, as the user types it.
pub(super) fn search(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) -> Result<(), String> {
    let using_core = state.borrow().using_core;
    if using_core {
        return mail_work::search(app, state, runtime);
    }
    render_current(app, state, runtime)
}

/// Shows another mailbox from its start, with its first message or the one
/// [`go_to`] asked for.
pub(super) fn choose_mailbox(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    scope: Scope,
) -> Result<(), String> {
    {
        let mut state = state.borrow_mut();
        state.set_scope(scope);
        state.pending_selection = state.opens_next.take();
        state.pending_selection_opens = state.pending_selection.is_some();
        state.restore_thread_message = None;
        state.mail_groups.clear();
        state.expanded_threads.clear();
        state.selected_thread_child = None;
        state.page = 1;
        state.next_cursor = None;
        state.selected_id = None;
        state.clear_checks();
        state.preview_closed = false;
    }
    refresh_from_source(app, state, runtime, false, &[])
}

/// Shows a mailbox, or what a search finds in it, for something other than
/// the list and its search field: a notification, an event, a saved search.
/// It opens `row`, or its first message, once its page is there.
pub(super) fn go_to(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    scope: Scope,
    query: &str,
    row: Option<i32>,
) {
    {
        let mut state = state.borrow_mut();
        state.query = query.to_owned();
        state.opens_next = row;
    }
    app.set_search_query(query.into());
    app.invoke_select_scope(scope.to_string().into());
}

/// Apply a worker-loaded first page without rebuilding the selected email
/// document. Historical Gmail pages can then make newly indexed mail visible
/// while scrolling, selection, and the retained Blitz renderer stay on the UI
/// thread and avoid repeated body preparation.
///
/// Refreshes re-read every loaded row up to a bound (`mail_work::refresh_limit`),
/// so the retained tail (everything beyond the refreshed head) is only rows
/// past that bound and the last rows that new mail pushed out of it. It is
/// kept as-is without re-querying it, so it can go stale relative to the
/// backend. `drop_ids` names messages known to no longer belong in the current
/// view (e.g. messages the user just archived/spammed/trashed) — the only
/// staleness this function actively corrects in that tail. Pass an empty
/// slice when the refresh does not follow a message-moving action.
///
/// Returns the list, whether it kept a tail, and the loaded rows the
/// refreshed ones replaced.
fn merge_refreshed_mail_head(
    mut current: Vec<MailMessage>,
    refreshed: Vec<MailMessage>,
    next_cursor: Option<MailCursor>,
    drop_ids: &[i32],
) -> (Vec<MailMessage>, bool, Vec<MailMessage>) {
    if next_cursor.is_none() {
        return (refreshed, false, current);
    }

    // The loaded rows after the last refreshed row come next in the
    // mailbox too, so they stay as they are, including rows new mail pushed
    // out of the refresh. When the last refreshed row was never loaded, the
    // refresh reached past rows that have left, which the loaded rows below
    // it would bring back, or new mail filled it, which would leave a gap
    // above them; the refreshed rows replace the list.
    let Some(tail_start) = refreshed
        .last()
        .and_then(|last| current.iter().position(|old| old.id == last.id))
        .map(|index| index + 1)
    else {
        return (refreshed, false, current);
    };
    let tail = current.split_off(tail_start);
    let refreshed_len = refreshed.len();
    let mut merged = refreshed;
    let mut known = merged
        .iter()
        .map(|message| message.id)
        .collect::<HashSet<_>>();
    merged.extend(
        tail.into_iter()
            .filter(|message| known.insert(message.id))
            .filter(|message| !drop_ids.contains(&message.id)),
    );
    let retained_tail = merged.len() > refreshed_len;
    (merged, retained_tail, current)
}

pub(super) fn carry_selected_detail(
    old_messages: &mut [MailMessage],
    refreshed: &mut [MailMessage],
    selected_id: Option<i32>,
) {
    let Some(selected_id) = selected_id else {
        return;
    };
    let Some(selected_detail) = old_messages
        .iter_mut()
        .find(|message| message.id == selected_id && !message.body_pending)
    else {
        return;
    };
    let Some(summary) = refreshed.iter_mut().find(|message| message.id == selected_id) else {
        return;
    };
    summary.html = selected_detail.html.take();
    summary.text = selected_detail.text.take();
    summary.to = std::mem::take(&mut selected_detail.to);
    summary.to_people = std::mem::take(&mut selected_detail.to_people);
    summary.cc_people = std::mem::take(&mut selected_detail.cc_people);
    summary.reply_to_people = std::mem::take(&mut selected_detail.reply_to_people);
    summary.reply_to_line = selected_detail.reply_to_line.take();
    summary.repeated_end = std::mem::take(&mut selected_detail.repeated_end);
    summary.reply_list = selected_detail.reply_list.take();
    summary.attachments = std::mem::take(&mut selected_detail.attachments);
    summary.body_pending = false;
}

pub(super) fn apply_background_mail_page(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    page: mail::MailPage,
    acted_on_ids: &[i32],
) {
    if !snapshot_is_current(state, page.account_revision) {
        return;
    }
    let deeper = deeper_refresh(&state.borrow(), &page);
    if let Some(rows) = deeper {
        if let Err(error) = mail_work::refresh_rows(app, state, runtime, rows, acted_on_ids) {
            app.set_render_status(UiMessage::detail(
                "Background mail refresh failed: {}",
                error,
            ));
        }
        return;
    }
    if left_out_unasked(&state.borrow(), &page, acted_on_ids) {
        if let Err(error) = mail_work::refresh(app, state, runtime, true, acted_on_ids) {
            app.set_render_status(UiMessage::detail(
                "Background mail refresh failed: {}",
                error,
            ));
        }
        return;
    }
    let mail::MailPage {
        mut messages,
        labels,
        mailboxes,
        next_cursor,
        order,
        start,
        open_row,
        ..
    } = page;
    let end_out_of_sight = end_out_of_sight(app);
    let mut beside = (None, None);
    let selection_removed = {
        let mut state = state.borrow_mut();
        state.labels = labels;
        let mut old_messages = std::mem::take(&mut state.messages);
        let old_order = filtered_messages(
            &old_messages,
            state.scope,
            if state.using_core { "" } else { &state.query },
            &state.search_filter,
            open_conversation(&state),
        )
        .into_iter()
        // A row listed on its own has no neighbor to move on to.
        .filter(|message| !message.detached)
        .map(|message| message.id)
        .collect::<Vec<_>>();
        let expanded_ids = state.expanded_threads.expanded_ids();
        let old_expanded_meta: HashMap<i32, (i64, i64, bool, bool)> = expanded_ids
            .iter()
            .filter_map(|id| {
                old_messages
                    .iter()
                    .find(|row| row.id == *id)
                    .map(|row| (*id, (row.message_count, row.date_ms, row.unread, row.starred)))
            })
            .collect();
        carry_selected_detail(&mut old_messages, &mut messages, state.selected_id);

        let old_counts = state
            .mailboxes
            .iter()
            .filter_map(|mailbox| {
                Some((mailbox.scope?, (mailbox.count, mailbox.spam_trash_overlap)))
            })
            .collect::<HashMap<_, _>>();
        let mut mailboxes = mailboxes;
        for mailbox in &mut mailboxes {
            if let Some(&(count, overlap)) = mailbox.scope.and_then(|scope| old_counts.get(&scope))
            {
                mailbox.count = count;
                mailbox.spam_trash_overlap = overlap;
            }
        }

        let old_next_cursor = state.next_cursor;
        // Rows in the other order, or from another start, have no place in
        // these.
        if order != state.list_order || start != state.window_start {
            old_messages.clear();
            state.list_order = order;
            state.window_start = start;
        }
        // The refresh goes on from the rows before a row listed on its own.
        let apart = old_messages.pop_if(|row| row.detached);
        let old_ids = old_messages.iter().map(|row| row.id).collect::<Vec<_>>();
        let (had, read) = (old_messages.len(), messages.len());
        let (mut merged, retained_tail, replaced) =
            merge_refreshed_mail_head(old_messages, messages, next_cursor, acted_on_ids);
        let mut next = if retained_tail {
            old_next_cursor
        } else {
            next_cursor
        };
        // A list at its top is as long as the user scrolled it. The rows
        // that new mail pushed past its end leave it, and load again when
        // the list is scrolled there. Only a mailbox's rows tell where their
        // list goes on, so a search keeps them.
        let kept = kept_conversation(&state);
        if retained_tail
            && end_out_of_sight
            && matches!(
                next_cursor,
                Some(MailCursor::Thread(_) | MailCursor::Message(_))
            )
            && let Some(stay) = rows_that_stay(&merged, had.max(read), kept, &state)
        {
            let past = merged.split_off(stay);
            next = merged.last().map(mail::cursor_of);
            // The reader's conversation stays, listed on its own.
            if let Some(mut row) = past.into_iter().find(|row| Some(row.id) == kept) {
                row.detached = true;
                merged.push(row);
            }
        }
        state.messages = merged;
        if !state.expanded_threads.is_empty() {
            let surviving = state
                .messages
                .iter()
                .filter(|row| row.message_count > 1)
                .map(|row| row.id)
                .collect::<HashSet<_>>();
            state.expanded_threads.retain_visible(&surviving);
            if state
                .selected_thread_child
                .is_some_and(|(parent, _)| !state.expanded_threads.is_expanded(parent))
            {
                state.selected_thread_child = None;
            }
            if let Some(core) = state.core.clone() {
                let to_reload = state
                    .expanded_threads
                    .expanded_ids()
                    .into_iter()
                    .filter_map(|id| {
                        let row = state.messages.iter().find(|row| row.id == id)?;
                        let meta = (row.message_count, row.date_ms, row.unread, row.starred);
                        (old_expanded_meta.get(&id) != Some(&meta)).then(|| row.clone())
                    })
                    .collect::<Vec<_>>();
                for row in to_reload {
                    if let Ok(children) = runtime.block_on(core.load_thread_outline_messages(&row))
                    {
                        state.expanded_threads.expand(row.id, children);
                    }
                }
            }
        }
        state.set_mailboxes(mailboxes);
        state.next_cursor = next;
        // Mail that arrives pushes the reader's conversation down the list,
        // further than a refresh reads when there is much of it. Its row is
        // then missing from these rows without having left the list, which
        // the store tells apart: the row stays, listed on its own after rows
        // that load as the list is scrolled. A search for unread mail stops
        // finding the conversation once it is read, which showing it does.
        // Its row then stays where it is, as with the filter for unread mail.
        let left_out = kept_conversation(&state).filter(|id| {
            !acted_on_ids.contains(id) && !state.messages.iter().any(|row| row.id == *id)
        });
        if let Some(id) = left_out
            && let Some(found) = open_row.filter(|found| found.id == id)
            && let Some(mut row) = found.row
        {
            if let Some(mut old) = apart.into_iter().chain(replaced).find(|row| row.id == id) {
                carry_selected_detail(
                    std::slice::from_mut(&mut old),
                    std::slice::from_mut(&mut row),
                    Some(id),
                );
            }
            let place = old_ids
                .iter()
                .position(|old| *old == id)
                .filter(|_| found.read_since);
            match place {
                Some(place) => {
                    let now = |id: &i32| state.messages.iter().position(|row| row.id == *id);
                    let (above, below) = (&old_ids[..place], &old_ids[place + 1..]);
                    // Older rows can have come in below the last one.
                    let at = below
                        .iter()
                        .find_map(now)
                        .or_else(|| above.iter().rev().find_map(now).map(|at| at + 1))
                        .unwrap_or(state.messages.len());
                    state.messages.insert(at, row);
                }
                None => {
                    row.detached = true;
                    state.messages.push(row);
                }
            }
        }
        // Check against `rendered_id` (what the reading pane actually shows),
        // not `selected_id`: callers are free to clear or redirect the latter
        // before refreshing, and doing so must not be able to make this look
        // like "nothing needs repainting" when the previously-rendered
        // message is in fact gone. A hidden window without its mail view has
        // yet to show the message that took the place of one that is gone.
        let shown = if app.get_view_released() {
            kept_conversation(&state)
        } else {
            state.rendered_id
        };
        let removed = shown
            .filter(|rendered_id| !state.messages.iter().any(|row| row.id == *rendered_id));
        if let Some(removed_id) = removed {
            // Archiving or trashing the open message should advance to the
            // row that took its place, not jump back to the top of the list.
            let visible = filtered_messages(
                &state.messages,
                state.scope,
                if state.using_core { "" } else { &state.query },
                &state.search_filter,
                open_conversation(&state),
            )
            .into_iter()
            .map(|message| {
                let unread = message.unread && !mail_work::leaving(&state, message.id);
                (message.id, unread)
            })
            .collect::<HashMap<_, _>>();
            let choice = app.global::<AfterRemoval>().get_choice();
            let next = |choice: &str| successor_selection(choice, &old_order, removed_id, &visible);
            state.selected_id = next(&choice);
            // With nothing left to move to, or to go back to the list, the
            // reader closes rather than jumping to another conversation.
            state.preview_closed = state.selected_id.is_none();
            beside = (next("next"), next("previous"));
        }
        removed
    };

    if let Some(removed_id) = selection_removed {
        // Normal selection also reveals a successor in a collapsed date group.
        let selected_id = state.borrow().selected_id;
        let result = match selected_id {
            Some(id) => select_message(app, state, runtime, id),
            None => render_current(app, state, runtime),
        };
        if let Err(error) = result {
            app.set_render_status(UiMessage::detail(
                "Background mail refresh failed: {}",
                error,
            ));
        }
        match selected_id {
            // What opens because the user took away the message before it is
            // read like one they chose. What opens because another device did
            // stays unread, and so does what opens behind another page.
            Some(id) if acted_on_ids.contains(&removed_id) && mail_shows(app) => {
                // The next unread one can be far from where the list is.
                if app.global::<AfterRemoval>().get_choice() == "nextUnread" {
                    app.invoke_reveal_open_row();
                }
                app.invoke_mark_opened(id);
            }
            Some(_) => {}
            None => app.invoke_return_to_mail_list(beside.0.unwrap_or(-1), beside.1.unwrap_or(-1)),
        }
    } else {
        refresh_rows_only(app, state, runtime);
        refresh_list_metadata(app, state);
    }
    // A live refresh may change both the list height and its continuation
    // cursor. Let the one-shot viewport check prefetch again when necessary.
    app.set_mail_list_revision(app.get_mail_list_revision().wrapping_add(1));
}

/// Whether the rows that new mail pushes past the list's end leave it
/// unseen. The list shows its first rows, where new ones show at once and
/// move the others down, and its last rows are further below than where it
/// asks for more. A list scrolled further keeps the rows it shows in place,
/// wherever they end up, and a position still being restored counts as where
/// the list is.
fn end_out_of_sight(app: &AppWindow) -> bool {
    let ui = app.global::<TabsUi>();
    let restoring = ui.get_list_restore();
    let offset = if restoring >= 0.0 {
        restoring
    } else {
        ui.get_list_offset()
    };
    offset < 1.0 && !ui.get_list_near_end()
}

/// How many of `rows` stay when a refresh left the list longer than `had`,
/// the rows it had or the rows the refresh read: those, and the rows down to
/// the reader's conversation, `kept`, while one refresh still reads that far.
/// None when all of them stay: the list is no longer, or a row past that is
/// checked.
fn rows_that_stay(
    rows: &[MailMessage],
    had: usize,
    kept: Option<i32>,
    state: &InboxState,
) -> Option<usize> {
    let most = usize::try_from(mail_work::refresh_limit(usize::MAX, &state.query)).ok()?;
    let reader = kept
        .and_then(|id| rows.iter().position(|row| row.id == id))
        .filter(|at| *at < most)
        .map_or(0, |at| at + 1);
    let stay = had.max(reader);
    (stay < rows.len()
        && !rows[stay..]
            .iter()
            .any(|row| state.checked_ids.contains(&row.id)))
    .then_some(stay)
}

/// Whether `page` leaves the conversation the list keeps out of its rows
/// without having looked for it. Its refresh began for another conversation,
/// or for none, so it cannot tell a conversation that left the list from one
/// that mail pushed down it, or in a search from one that was read. The list
/// waits for a refresh that looks.
fn left_out_unasked(state: &InboxState, page: &mail::MailPage, acted_on_ids: &[i32]) -> bool {
    kept_conversation(state).is_some_and(|id| {
        (page.next_cursor.is_some() || !state.query.trim().is_empty())
            && !acted_on_ids.contains(&id)
            && page.open_row.as_ref().is_none_or(|found| found.id != id)
            && !page.messages.iter().any(|row| row.id == id)
            && state.messages.iter().any(|row| row.id == id)
    })
}

/// Offer the rows before a list opened further down.
fn add_earlier_row(entries: &mut Vec<MailListEntry>, window_start: Option<MailCursor>) {
    if window_start.is_some() {
        entries.insert(0, earlier_entry());
    }
}

/// Say how much older unread mail only the server has, at the list's old
/// end.
fn add_server_only_note(entries: &mut Vec<MailListEntry>, count: u32, order: ListOrder) {
    if count == 0 {
        return;
    }
    match order {
        ListOrder::NewestFirst => entries.push(server_only_entry(count)),
        ListOrder::OldestFirst => entries.insert(0, server_only_entry(count)),
    }
}

/// Rows to read instead when a refresh shares no row with the list while the
/// reader shows one of them: new mail filled the refresh and pushed the open
/// conversation below it. Each read is twice as long, up to one store read;
/// a conversation further down than that stays listed on its own.
fn deeper_refresh(state: &InboxState, page: &mail::MailPage) -> Option<usize> {
    let open = kept_conversation(state)?;
    let read = page.messages.len();
    let most = usize::try_from(mail_work::refresh_limit(usize::MAX, &state.query)).ok()?;
    let loaded = state
        .messages
        .iter()
        .map(|row| row.id)
        .collect::<HashSet<_>>();
    (page.next_cursor.is_some()
        && read < most
        && loaded.contains(&open)
        && !page.messages.iter().any(|row| loaded.contains(&row.id)))
    .then_some(read * 2)
}

/// Put the rows before the first one in front of the list, and say where it
/// starts now: at its start once no rows are left before.
pub(super) fn prepend_mail_page(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    page: mail::MailPage,
) {
    if !snapshot_is_current(state, page.account_revision) {
        return;
    }
    {
        let mut state = state.borrow_mut();
        let mut rows = page.messages;
        // These rows may bring a row listed on its own: then it is in its
        // place, with the body the reader shows.
        if let Some(mut apart) = state.messages.pop_if(|row| row.detached) {
            if rows.iter().any(|loaded| loaded.id == apart.id) {
                let id = apart.id;
                carry_selected_detail(std::slice::from_mut(&mut apart), &mut rows, Some(id));
            } else {
                state.messages.push(apart);
            }
        }
        let known = state
            .messages
            .iter()
            .map(|message| message.id)
            .collect::<HashSet<_>>();
        let mut messages = rows
            .into_iter()
            .filter(|message| !known.contains(&message.id))
            .collect::<Vec<_>>();
        messages.append(&mut state.messages);
        state.messages = messages;
        let window_start = page
            .next_cursor
            .and(state.messages.first())
            .map(|first| mail::cursor_before_row(first, state.list_order));
        state.window_start = window_start;
        state.labels = page.labels;
    }
    // As with pagination, only the list changes.
    refresh_rows_only(app, state, runtime);
    refresh_list_metadata(app, state);
    app.set_mail_list_revision(app.get_mail_list_revision().wrapping_add(1));
}

pub(super) fn append_mail_page(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    cursor: MailCursor,
    page: mail::MailPage,
) -> Result<(), String> {
    if !snapshot_is_current(state, page.account_revision) {
        return Ok(());
    }
    if page.next_cursor == Some(cursor) {
        return Err("mail pagination cursor did not advance".to_owned());
    }

    let mut state_mut = state.borrow_mut();
    let mut rows = page.messages;
    // These rows come before a row listed on its own, or bring it: then it
    // is in its place, with the body the reader shows.
    let mut apart = state_mut.messages.pop_if(|row| row.detached);
    if let Some(row) = apart.as_mut()
        && rows.iter().any(|loaded| loaded.id == row.id)
    {
        let id = row.id;
        carry_selected_detail(std::slice::from_mut(row), &mut rows, Some(id));
        apart = None;
    }
    // A list that ends without that row gets a refresh, which looks for it.
    let ended_without = apart.is_some() && page.next_cursor.is_none();
    let mut known_ids = state_mut
        .messages
        .iter()
        .map(|message| message.id)
        .collect::<HashSet<_>>();
    state_mut.messages.extend(
        rows.into_iter()
            .filter(|message| known_ids.insert(message.id)),
    );
    state_mut.messages.extend(apart);
    state_mut.labels = page.labels;
    state_mut.next_cursor = page.next_cursor;
    drop(state_mut);

    // Pagination changes only the list. Re-preparing the selected HTML body
    // here discarded already decoded images and launched another batch of
    // remote requests; opening one of the newly appended rows could then sit
    // behind those stale requests. Keep the retained Blitz document intact.
    refresh_rows_only(app, state, runtime);
    refresh_list_metadata(app, state);
    app.set_mail_list_revision(app.get_mail_list_revision().wrapping_add(1));
    if ended_without {
        mail_work::refresh(app, state, runtime, true, &[])?;
    }
    Ok(())
}

pub(super) fn select_message(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    id: i32,
) -> Result<(), String> {
    {
        let mut state = state.borrow_mut();
        let Some(date_ms) = state.messages.iter().find(|row| row.id == id).map(|row| row.date_ms) else {
            return Ok(());
        };
        if state.query.trim().is_empty() && app.get_group_mail_by_date() {
            state.mail_groups.reveal(&mail_group_key(
                date_ms,
                Local::now(),
                date_format::current().first_weekday(),
            ));
        }
        // A restored tab's open message belongs to its own conversation.
        if state
            .restore_thread_message
            .is_some_and(|(conversation, _)| conversation != id)
        {
            state.restore_thread_message = None;
        }
        if state
            .selected_thread_child
            .is_some_and(|(parent, _)| parent != id)
        {
            state.selected_thread_child = None;
        }
        state.selected_id = Some(id);
        state.preview_closed = false;
    }
    let result = render_current(app, state, runtime);
    prefetch_neighbours(app, state, runtime);
    result
}

/// Expands or collapses a multi-message conversation row inline in the list.
pub(super) fn toggle_thread_expanded(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    row_id: i32,
) -> Result<(), String> {
    let action = {
        let mut state = state.borrow_mut();
        if state.expanded_threads.collapse(row_id) {
            if state
                .selected_thread_child
                .is_some_and(|(parent, _)| parent == row_id)
            {
                state.selected_thread_child = None;
            }
            None
        } else {
            let row = state
                .messages
                .iter()
                .find(|row| row.id == row_id && row.message_count > 1 && row.message_id.is_none())
                .cloned();
            let Some(row) = row else {
                return Ok(());
            };
            if state.conversation_owner_id == Some(row_id) && state.conversation_messages.len() > 1
            {
                let mut children = state
                    .conversation_messages
                    .iter()
                    .map(strip_for_thread_child)
                    .collect::<Vec<_>>();
                children.sort_by_key(|message| (message.date_ms, message.id));
                state.expanded_threads.expand(row_id, children);
                None
            } else {
                Some((state.core.clone(), row))
            }
        }
    };
    if let Some((Some(core), row)) = action {
        let children = runtime.block_on(core.load_thread_outline_messages(&row))?;
        let mut state = state.borrow_mut();
        if children.len() > 1 {
            state.expanded_threads.expand(row_id, children);
        }
    }
    refresh_rows_only(app, state, runtime);
    Ok(())
}

/// Selects a specific individual message shown beneath an expanded conversation
/// row in the mail list, opening the conversation focused on that message.
pub(super) fn select_thread_child(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    parent_id: i32,
    message_id: i32,
) -> Result<(), String> {
    let existing_index = {
        let mut state = state.borrow_mut();
        if !state.messages.iter().any(|row| row.id == parent_id) {
            return Ok(());
        }
        state.selected_thread_child = Some((parent_id, message_id));
        if state.conversation_owner_id == Some(parent_id)
            && !state.conversation_messages.is_empty()
        {
            state
                .conversation_messages
                .iter()
                .position(|message| message.id == message_id)
        } else {
            state.restore_thread_message = Some((parent_id, message_id));
            None
        }
    };
    if let Some(index) = existing_index {
        let already_active = {
            let mut state = state.borrow_mut();
            let same = state.selected_id == Some(parent_id)
                && !state.preview_closed
                && state.conversation_selected_index == index;
            state.selected_id = Some(parent_id);
            state.preview_closed = false;
            same
        };
        if already_active {
            refresh_rows_only(app, state, runtime);
            return Ok(());
        }
        let idx = i32::try_from(index).unwrap_or(i32::MAX);
        return select_thread_message(app, state, runtime, idx);
    }
    select_message(app, state, runtime, parent_id)
}

fn strip_for_thread_child(message: &MailMessage) -> MailMessage {
    let mut child = message.clone();
    child.html = None;
    child.text = None;
    child.attachments.clear();
    child.has_replied = false;
    child.labels.clear();
    child.first_attachment = None;
    child.attachment_total = 0;
    child.verification_code = None;
    child.reply_reminder_due = false;
    child.reply_reminder_at = None;
    child
}

fn build_expanded_children(
    state: &InboxState,
    visible: &[&MailMessage],
) -> (HashMap<i32, Vec<EmailRow>>, Vec<String>) {
    if state.expanded_threads.is_empty() {
        return (HashMap::new(), Vec::new());
    }
    let empty_checked = HashSet::new();
    let mut map = HashMap::new();
    let mut domains = Vec::new();
    for parent in visible {
        if parent.message_count <= 1 {
            continue;
        }
        let Some(children) = state.expanded_threads.messages(parent.id) else {
            continue;
        };
        if children.len() <= 1 {
            continue;
        }
        let ordered: Vec<&MailMessage> = match state.list_order {
            ListOrder::NewestFirst => children.iter().rev().collect(),
            ListOrder::OldestFirst => children.iter().collect(),
        };
        for child in &ordered {
            if !child.domain.is_empty() {
                domains.push(child.domain.clone());
            }
        }
        let mut rows = make_rows(
            &ordered,
            None,
            &empty_checked,
            &state.favicon_icons,
            &state.labels,
            &state.account_presentation,
        );
        for row in &mut rows {
            row.show_account_marker = false;
            row.message_count = 1;
        }
        map.insert(parent.id, rows);
    }
    (map, domains)
}

/// Reads ahead the stored conversations of the rows above and below the
/// selected one, for `select_message` to open at once, while mail shows.
pub(super) fn prefetch_neighbours(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    if !mail_shows(app) {
        return;
    }
    let ids = [app.get_next_email_id(), app.get_previous_email_id()];
    let Ok(state) = state.try_borrow() else {
        return;
    };
    let Some(core) = state.core.as_ref() else {
        return;
    };
    let rows = ids
        .iter()
        .filter(|id| **id >= 0)
        .filter_map(|id| state.messages.iter().find(|row| row.id == *id).cloned())
        .collect::<Vec<_>>();
    crate::body_prefetch::load(core, runtime, rows);
}

/// The row that `choice` goes on to from `removed_id`, of those around its
/// place in the previous list order that are still there. `visible` says of
/// each whether it is unread.
fn successor_selection(
    choice: &str,
    old_order: &[i32],
    removed_id: i32,
    visible: &HashMap<i32, bool>,
) -> Option<i32> {
    let index = old_order.iter().position(|id| *id == removed_id)?;
    let there = |id: &&i32| visible.contains_key(id);
    let (above, below) = (&old_order[..index], &old_order[index + 1..]);
    let below: Vec<_> = below.iter().filter(there).copied().collect();
    let above: Vec<_> = above.iter().rev().filter(there).copied().collect();
    crate::mail_navigation::after_removal(choice, &below, &above, |id| visible[&id])
}

fn adjacent_message_ids<M: std::borrow::Borrow<MailMessage>>(
    messages: &[M],
    selected_id: Option<i32>,
) -> (i32, i32) {
    let Some(selected_index) =
        selected_id.and_then(|id| {
            messages
                .iter()
                .position(|message| std::borrow::Borrow::borrow(message).id == id)
        })
    else {
        return (-1, -1);
    };
    // The rows next to a row listed on its own are not loaded.
    if std::borrow::Borrow::borrow(&messages[selected_index]).detached {
        return (-1, -1);
    }
    let previous_id = selected_index
        .checked_sub(1)
        .and_then(|index| messages.get(index))
        .map(|message| std::borrow::Borrow::borrow(message).id)
        .unwrap_or(-1);
    let next_id = messages
        .get(selected_index + 1)
        .map(|message| std::borrow::Borrow::borrow(message).id)
        .unwrap_or(-1);
    (previous_id, next_id)
}

/// Whether there is a mail view: another view can show, and a hidden window
/// lets go of its own.
pub(crate) fn mail_shows(app: &AppWindow) -> bool {
    app.get_active_view() == "mail" && !app.get_view_released()
}

/// Mail gives way to another view. Its reader lets go of the message, thus
/// the next one shows together with the list.
pub(super) fn leave_mail(app: &AppWindow, state: &mut InboxState) {
    state.new_list = true;
    state.email_renderer.borrow_mut().clear();
    release_unselected_bodies(&mut state.messages, None);
    clear_reader_projection(&ReaderRef::main(app));
    let reader = app.global::<ReaderUi>();
    reader.set_selected_source("".into());
    reader.set_selected_plain_text("".into());
    // The next reader starts at the top, and tabs scroll it back.
    reader.set_email_scroll_y(0.0);
}

pub(super) fn render_current(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) -> Result<(), String> {
    if !mail_shows(app) {
        crate::body_prefetch::clear();
        next_reader_generation();
        OPENING.set(None);
        let mut state = state.borrow_mut();
        mail_work::stop_keeping(&state);
        state.email_renderer.borrow_mut().clear();
        release_unselected_bodies(&mut state.messages, None);
        // The window comes back to the message of the conversation it left.
        if app.get_view_released()
            && let Some(owner) = state.conversation_owner_id
            && let Some(message) = state
                .conversation_messages
                .get(state.conversation_selected_index)
        {
            let shown = message.id;
            state.restore_thread_message =
                message_to_reopen(&state, owner).map(|message| (owner, message));
            let mut renderer = state.email_renderer.borrow_mut();
            // Mail that comes meanwhile gets here again, with nothing to take.
            if let Some(end) = renderer.repeated_end.take() {
                renderer.left_end = Some((shown, end));
            }
        }
        // The message shown last is gone, and the one after it opens when the
        // window shows.
        if app.get_view_released() && state.rendered_id != state.selected_id {
            state.rendered_id = None;
            // What to reopen in it went with it.
            if state
                .restore_thread_message
                .is_some_and(|(conversation, _)| Some(conversation) != state.selected_id)
            {
                state.restore_thread_message = None;
            }
        }
        state.conversation_owner_id = None;
        state.conversation_messages.clear();
        state.conversation_selected_index = 0;
        state.conversation_rows.set_vec(Vec::new());
        state.kept.clear();
        app.global::<ReaderUi>().set_email_tiles(Default::default());
        app.global::<ReaderUi>().set_email_links(Default::default());
        return Ok(());
    }
    if mail_work::keeps_shown(&state.borrow()) {
        return Ok(());
    }
    let new_list = std::mem::take(&mut state.borrow_mut().new_list);
    // Keep list rows lightweight. SQLite already owns the durable body cache.
    {
        let mut state = state.borrow_mut();
        release_detached_row(&mut state);
        if state.using_core {
            let selected = state.selected_id.filter(|_| !state.preview_closed);
            release_unselected_bodies(&mut state.messages, selected);
        }
    }
    let (email_renderer, use_wgpu, open) = {
        let state = state.borrow();
        (
            Rc::clone(&state.email_renderer),
            state.use_wgpu,
            // Both projections below list the same rows.
            open_conversation(&state),
        )
    };
    let (
        scope,
        query,
        selected_id,
        visible_ids,
        visible_count,
        total_count,
        next_cursor,
        using_core,
        favicon_icons,
        search_filter,
        inbox_count,
        labels,
        account_presentation,
    ) = {
        let state = state.borrow();
        let messages = filtered_messages(
            &state.messages,
            state.scope,
            if state.using_core { "" } else { &state.query },
            &state.search_filter,
            open,
        );
        let visible_count = if state.using_core {
            messages.len()
        } else {
            paged_visible_count(state.page, messages.len())
        };
        let visible = &messages[..visible_count];
        let selected_id = if state.preview_closed {
            None
        } else {
            state
                .selected_id
                .filter(|id| visible.iter().any(|email| email.id == *id))
                .or_else(|| visible.first().map(|email| email.id))
        };
        (
            state.scope,
            state.query.clone(),
            selected_id,
            visible.iter().map(|email| email.id).collect::<HashSet<_>>(),
            visible_count,
            messages.len(),
            state.next_cursor,
            state.using_core,
            state.favicon_icons.clone(),
            state.search_filter.clone(),
            state.inbox_count,
            state.labels.clone(),
            state.account_presentation.clone(),
        )
    };

    let (selection_changed, checked_ids) = {
        let mut state = state.borrow_mut();
        let row = selected_id.and_then(|id| state.messages.iter().find(|row| row.id == id));
        let other_message = row.is_some_and(|row| opens_anew(&state, row));
        let searched = !state.query.trim().is_empty();
        state.rendered_from = row.map(|row| (state.scope, searched, row.listed_for()));
        let selection_changed = state.rendered_id != selected_id || other_message;
        state.selected_id = selected_id;
        state.rendered_id = selected_id;
        state.checked_ids = state.checked_rows(&visible_ids);
        (selection_changed, state.checked_ids.clone())
    };
    let mut opened_from_cache = false;
    if selection_changed {
        let mut state = state.borrow_mut();
        state.conversation_owner_id = None;
        state.conversation_messages.clear();
        state.conversation_selected_index = 0;
        state.kept.clear();
        if let Some(core) = &state.core
            && let Some(row) = state
                .messages
                .iter()
                .find(|row| Some(row.id) == selected_id)
            && let Some(thread_id) = row.thread_id
        {
            #[cfg(desktop)]
            let windows = crate::reader_window::open_threads();
            #[cfg(not(desktop))]
            let windows = Vec::new();
            let colors = crate::message_appearance::EmailAppearance::from_app(app);
            core.repeated_ends
                .show(thread_id, row.message_id, &windows, colors);
        }
        // A conversation read ahead opens with its body now
        // instead of a frame after the snippet. It is loaded again when it
        // shows, as an uncached row would be, in case it changed. A new list
        // doesn't wait for a long one, which takes a while to lay out.
        if let Some(id) = selected_id
            && state.restore_thread_message.is_none()
            && let Some(row) = state.messages.iter().find(|row| row.id == id).cloned()
            && let Some(mut conversation) = crate::body_prefetch::take(&row)
            && !conversation.messages.is_empty()
            && !(new_list && mail_work::opens_long(&conversation))
        {
            // What it repeats can have been found after it was read.
            let opening_index = conversation.opening_index();
            if let Some(core) = &state.core
                && let (earlier, [message, ..]) = conversation.messages.split_at_mut(opening_index)
                && let Some(end) = core.repeated_ends.found(i64::from(message.id))
                // One that wasn't here can have come since.
                && end.missing_in.is_none()
                && end.messages.iter().all(|quoted| {
                    !core.repeated_ends.was_unread(quoted.id)
                        && earlier.iter().any(|message| {
                            i64::from(message.id) == quoted.id
                                && (!message.unread || message.is_outgoing)
                        })
                })
            {
                message.repeated_end = end;
            }
            let any_body_pending =
                conversation.messages.iter().any(|message| message.body_pending);
            state.conversation_selected_index = conversation.opening_index();
            state.conversation_messages = conversation.messages;
            state.conversation_owner_id = Some(id);
            if let Some(row) = state.messages.iter_mut().find(|row| row.id == id) {
                row.body_pending = any_body_pending;
            }
            opened_from_cache = true;
        }
    }

    let (
        selected_email,
        projected_rows,
        list_projection,
        previous_email_id,
        next_email_id,
        visible_domains,
        email_rows,
        mail_list_entries,
    ) = {
        let state = state.borrow();
        let messages = filtered_messages(
            &state.messages,
            state.scope,
            if state.using_core { "" } else { &state.query },
            &state.search_filter,
            open,
        );
        let visible = &messages[..visible_count];
        let selected_email = selected_id
            .and_then(|id| visible.iter().find(|email| email.id == id))
            .map(|email| (**email).clone());
        let projected_rows = make_rows(
            visible,
            selected_id,
            &checked_ids,
            &favicon_icons,
            &labels,
            &account_presentation,
        );
        let list_projection = project_mail_list(
            visible,
            &projected_rows,
            &state.mail_groups,
            query.trim().is_empty() && app.get_group_mail_by_date(),
            state.list_order,
            Local::now(),
            date_format::current().first_weekday(),
        );
        let (expanded_children, child_domains) = build_expanded_children(&state, visible);
        let mut list_projection = expand_thread_entries(
            list_projection,
            &expanded_children,
            state.selected_thread_child,
        );
        add_server_only_note(
            &mut list_projection,
            state.server_only_note(),
            state.list_order,
        );
        server_search::add_row(&mut list_projection, &state);
        add_earlier_row(&mut list_projection, state.window_start);
        let (previous_email_id, next_email_id) = adjacent_message_ids(visible, selected_id);
        let mut domains = icon_domains(visible.iter().copied());
        domains.extend(child_domains);
        (
            selected_email,
            projected_rows,
            list_projection,
            previous_email_id,
            next_email_id,
            domains,
            Rc::clone(&state.email_rows),
            Rc::clone(&state.mail_list_entries),
        )
    };
    reconcile_model_rows_by(
        &email_rows,
        projected_rows,
        |row| row.id,
        same_email_row,
    );
    reconcile_model_rows_by(
        &mail_list_entries,
        list_projection,
        mail_list_entry_key,
        same_mail_list_entry,
    );
    server_search::show(app, &state.borrow());
    crate::whole_list::show(app, state, visible_ids.len());
    refresh_sidebar(state);
    saved_searches::show(app, &state.borrow());
    let title = list_title(&state.borrow());
    show_list_title(app, &title);
    show_open_folder_refusal(app, &state.borrow());
    app.set_mail_spans_accounts(state.borrow().view_spans_accounts());
    crate::mail_limits::show_trash(app, &state.borrow());
    app.global::<SnoozeUi>().set_view(scope == Scope::Snoozed);
    app.global::<SwipeSettings>()
        .set_own_folder(matches!(scope, Scope::Folder(_)));
    app.set_mail_oldest_first(state.borrow().list_order == ListOrder::OldestFirst);
    crate::list_columns::show(app, &state.borrow());
    app.set_selected_scope(scope.into());
    // New mail starts from the account the view shows (#571).
    crate::account_controller::prefer_shown_compose_account(app, &state.borrow());
    app.set_search_query(query.clone().into());
    app.set_unified_count(sidebar_badge_text(inbox_count).into());
    app.set_search_filter(search_filter.into());
    app.set_can_load_more(if using_core {
        next_cursor.is_some()
    } else {
        visible_count < total_count
    });
    // An empty reader stays empty until its message shows.
    if selected_email.is_none() {
        app.set_has_selected(false);
    }
    app.set_previous_email_id(previous_email_id);
    app.set_next_email_id(next_email_id);
    state.borrow().queue_warm_start_update();
    schedule_favicon_fetches(app, state, runtime, &visible_domains);
    // Conversation windows show the labels the list's rows have now.
    #[cfg(desktop)]
    crate::reader_window::list_changed();

    if let Some(email) = selected_email {
        // A newly selected message waits for the frame that shows the list's
        // new highlight, so the highlight answers the key press at once
        // (#1066). Its body is read meanwhile, so it shows with the message
        // instead of after its snippet. The reader keeps the previous
        // message, header and body, until then, and both change in the same
        // frame. A newer render drops the wait, so messages passed on the way
        // are never shown. A new list has no highlight to show before, and
        // shows together with its message.
        let generation = next_reader_generation();
        let waiting = OPENING.take();
        let opening = if selection_changed {
            Some(Opening {
                // A conversation opened from what was read ahead is loaded
                // again once it shows, also when another render comes while
                // it waits.
                reload: opened_from_cache,
                highlighted: false,
            })
        } else {
            waiting
        };
        let email_id = email.id;
        let show = {
            let app = app.as_weak();
            let state = Rc::clone(state);
            move || {
                if READER_GENERATION.get() != generation {
                    return Ok(());
                }
                OPENING.set(None);
                let Some(app) = app.upgrade() else {
                    return Ok(());
                };
                show_selected(
                    &app,
                    &state,
                    email,
                    // A render that comes while a new message waits still
                    // shows a new message.
                    opening.is_some(),
                    opening.is_some_and(|opening| opening.reload),
                    &favicon_icons,
                    &email_renderer,
                    use_wgpu,
                    using_core,
                )
            }
        };
        if let Some(opening) = opening
            && !opening.highlighted
            && !new_list
            && crate::next_frame::is_reported()
            && shows_message_beside_list(app)
        {
            let body_read = !using_core || conversation_read(&state.borrow(), email_id);
            if !body_read {
                app.global::<EmailReader>().invoke_ensure_body(email_id);
            }
            OPENING.set(Some(opening));
            let show = move || {
                if let Err(error) = show() {
                    tracing::warn!(%error, "a message could not be shown");
                }
            };
            let app = app.as_weak();
            crate::next_frame::after_next_frame(move || {
                if READER_GENERATION.get() != generation {
                    return;
                }
                if body_read {
                    show();
                    return;
                }
                OPENING.set(Some(Opening {
                    highlighted: true,
                    ..opening
                }));
                Timer::single_shot(BODY_WAIT, show);
                // The body may have come while the frame was drawn. It
                // renders again, which shows the message with it.
                if let Some(app) = app.upgrade() {
                    app.invoke_drain_message_load_updates();
                }
            });
            return Ok(());
        }
        show()
    } else {
        crate::body_prefetch::clear();
        next_reader_generation();
        OPENING.set(None);
        clear_selection_modes(app, &state.borrow());
        {
            let state = state.borrow();
            show_selected_labels(app, &state, &state.labels, None);
        }
        app.global::<EmailReader>().invoke_ensure_body(-1);
        email_renderer.borrow_mut().clear();
        state.borrow_mut().kept.clear();
        app.global::<OpenMessages>().set_count(1);
        app.global::<ReaderUi>().set_selected_sender("".into());
        app.global::<ReaderUi>().set_selected_address("".into());
        app.global::<ReaderUi>()
            .set_selected_subject(if query.trim().is_empty() {
                translated(app, &UiMessage::plain("No conversations in this folder"))
            } else {
                translated(app, &UiMessage::plain("No conversations match this search"))
            });
        app.global::<ReaderUi>().set_selected_time("".into());
        app.global::<ReaderUi>().set_selected_to("".into());
        app.global::<ReaderUi>()
            .set_selected_details(MessageDetails::default());
        app.global::<ReaderUi>().set_selected_label("".into());
        app.global::<ReaderUi>().set_selected_is_draft(false);
        app.global::<ReaderUi>().set_selected_draft_moves(false);
        app.global::<ReaderUi>().set_draft_beside(false);
        app.global::<ReaderUi>().set_selected_initials("?".into());
        app.global::<ReaderUi>().set_selected_starred(false);
        app.global::<ReaderUi>().set_selected_unread(false);
        app.global::<ReaderUi>()
            .set_selected_sender_verification("".into());
        apply_selected_favicon(&ReaderRef::main(app), None);
        app.global::<ReaderUi>()
            .set_email_tiles(ModelRc::new(VecModel::default()));
        app.global::<ReaderUi>().set_email_scroll_y(0.0);
        app.global::<ReaderUi>()
            .set_email_content_aspect(900.0 / 520.0);
        app.global::<ReaderUi>()
            .set_email_links(ModelRc::new(VecModel::default()));
        clear_reader_projection(&ReaderRef::main(app));
        crate::attachment_controller::clear(&ReaderRef::main(app));
        crate::translation::clear(&ReaderRef::main(app));
        crate::ai_features::clear(&ReaderRef::main(app));
        crate::quick_reply::clear(&ReaderRef::main(app));
        app.global::<EmailReader>().set_message_id(-1);
        app.global::<EmailReader>().set_authored_text("".into());
        app.global::<EmailReader>().set_notice("".into());
        app.global::<ReaderUi>().set_selected_plain_text("".into());
        app.global::<ReaderUi>().set_selected_source("".into());
        app.global::<ReaderUi>().set_selected_text("".into());
        app.global::<ReaderUi>().set_has_selection(false);
        app.global::<RemoteImages>().set_choosing(false);
        app.global::<ReaderUi>().set_remote_images_blocked(false);
        state.borrow().conversation_rows.set_vec(Vec::new());
        app.global::<ReaderUi>().set_selected_thread_index(0);
        app.set_render_status(UiMessage::plain(
            "Mail core is ready for account synchronization and message actions.",
        ));
        Ok(())
    }
}

thread_local! {
    /// Counts the main reader's updates, so a newly selected message waiting
    /// for the next frame is dropped once a newer update came.
    static READER_GENERATION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The newly selected message the reader doesn't show yet, if any.
    static OPENING: std::cell::Cell<Option<Opening>> = const { std::cell::Cell::new(None) };
}

/// How long a newly selected message waits for its body once its row is
/// highlighted. After that it shows its snippet until the body comes, as for
/// one the server has to send first. Together with that frame the wait stays
/// under the 0.1 s that still feels instantaneous
/// (https://www.nngroup.com/articles/response-times-3-important-limits/).
const BODY_WAIT: Duration = Duration::from_millis(50);

/// A newly selected message the reader doesn't show yet.
#[derive(Clone, Copy)]
struct Opening {
    /// It opens from what was read ahead, so it's loaded again once it shows.
    reload: bool,
    /// The frame that shows its row highlighted was drawn.
    highlighted: bool,
}

/// Whether the window shows the message beside the list. Otherwise it slides
/// in on a page of its own, which must not hold the message before it.
pub(super) fn shows_message_beside_list(app: &AppWindow) -> bool {
    !app.global::<TabsUi>().get_compact() && app.get_workspace_layout() != "minimal"
}

/// Drops a newly selected message the reader doesn't show yet.
pub(super) fn drop_opening(state: &mut InboxState) {
    if OPENING.take().is_some() {
        next_reader_generation();
        // The reader still shows the one before it, so the next one is new.
        state.rendered_id = None;
    }
}

/// Whether the conversation of the row `id` was read from the mail store.
fn conversation_read(state: &InboxState, id: i32) -> bool {
    state.conversation_owner_id == Some(id) && !state.conversation_messages.is_empty()
}

fn next_reader_generation() -> u64 {
    let generation = READER_GENERATION.get().wrapping_add(1);
    READER_GENERATION.set(generation);
    generation
}

/// What the reader drops when another message is selected.
fn clear_selection_modes(app: &AppWindow, state: &InboxState) {
    state.conversation_rows.set_vec(Vec::new());
    // "View plain text" is a message action, not a global display mode.
    app.global::<ReaderUi>().set_text_mode(false);
    app.global::<ReaderUi>().set_source_mode(false);
    crate::message_source::hide(&ReaderRef::main(app));
    app.global::<ReaderUi>().set_rendering_info_open(false);
}

/// Shows the selected message's label chips, and the label tool and the
/// buttons that go with its account and its folders, in the main reader.
fn show_selected_labels(
    app: &AppWindow,
    state: &InboxState,
    labels: &[flectar_mail_core::models::Label],
    selected: Option<&MailMessage>,
) {
    app.global::<ReaderUi>()
        .set_selected_account_uses_labels(selected.is_some_and(|email| {
            state.connected_accounts.iter().any(|account| {
                account.id == email.account_id && account.mail_protocol == MailProtocol::Gmail
            })
        }));
    app.global::<LocalMailUi>()
        .set_selected(selected.is_some_and(|email| {
            state.local_mail.map(|local| local.account_id) == Some(email.account_id)
        }));
    let reader = ReaderRef::main(app);
    crate::mail_limits::show_selected(&reader, selected);
    apply_label_rows(&reader, labels, selected, &state.label_search);
}

/// Shows the selected message in the main reader.
#[allow(clippy::too_many_arguments)]
fn show_selected(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    email: MailMessage,
    selection_changed: bool,
    reload: bool,
    favicon_icons: &HashMap<String, FaviconImages>,
    email_renderer: &Rc<RefCell<GpuEmailRenderer>>,
    use_wgpu: bool,
    using_core: bool,
) -> Result<(), String> {
    app.set_has_selected(true);
    if selection_changed {
        clear_selection_modes(app, &state.borrow());
    }
    {
        // The row as it is now, as its labels may have changed while it
        // waited for the frame.
        let state = state.borrow();
        let row = state.messages.iter().find(|row| row.id == email.id);
        show_selected_labels(app, &state, &state.labels, Some(row.unwrap_or(&email)));
    }
    let email_id = email.id;
    let thread_subject = email.subject.clone();
    // Messages kept open follow the conversation's active message (#435).
    {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let active = (state.conversation_owner_id == Some(email_id))
            .then(|| {
                state
                    .conversation_messages
                    .get(state.conversation_selected_index)
            })
            .flatten()
            .map(|message| message.id);
        match active {
            Some(active) => kept_messages::reconcile(app, state, active),
            None => state.kept.clear(),
        }
    }
    let (mut display_email, conversation_ready, conversation_selected_index, sent_here) = {
        let state = state.borrow();
        app.global::<ReaderUi>()
            .set_draft_beside(state.draft_beside().is_some());
        let conversation_ready = state.conversation_owner_id == Some(email_id)
            && !state.conversation_messages.is_empty();
        // A reply reminder waits on mail the user sent in the
        // conversation.
        let sent_here = if conversation_ready {
            state
                .conversation_messages
                .iter()
                .any(|message| message.is_outgoing)
        } else {
            email.is_outgoing || email.has_replied
        };
        let display_email = conversation_ready
            .then(|| {
                state
                    .conversation_messages
                    .get(state.conversation_selected_index)
                    .cloned()
            })
            .flatten()
            .unwrap_or(email);
        if conversation_ready {
            let viewport_width = email_viewport_size(&ReaderRef::main(app)).0;
            let kept = kept_messages::rows(&state, viewport_width);
            reconcile_model_rows_by(
                &state.conversation_rows,
                make_thread_rows(
                    &state.conversation_messages,
                    state.conversation_selected_index,
                    favicon_icons,
                    &kept,
                ),
                |row| row.index,
                PartialEq::eq,
            );
        }
        app.global::<OpenMessages>()
            .set_count(i32::try_from(state.kept.open.count()).unwrap_or(i32::MAX));
        (
            display_email,
            conversation_ready,
            state.conversation_selected_index,
            sent_here,
        )
    };
    if conversation_ready {
        display_email.subject = thread_subject;
    }
    app.global::<ReaderUi>()
        .set_selected_thread_index(if conversation_ready {
            i32::try_from(conversation_selected_index).unwrap_or(i32::MAX)
        } else {
            0
        });
    if reload
        || (using_core || display_email.body_pending)
            && (!conversation_ready || display_email.html.is_none())
    {
        app.global::<EmailReader>()
            .invoke_ensure_body(if conversation_ready {
                display_email.id
            } else {
                email_id
            });
    }
    apply_selected_favicon(
        &ReaderRef::main(app),
        favicon_icons.get(&display_email.domain),
    );
    let reminder = app.global::<ReminderUi>();
    reminder.set_open_remind_time(
        display_email
            .reply_reminder_at
            .map(|at| upcoming_time(at, &Local::now()))
            .unwrap_or_default()
            .into(),
    );
    reminder.set_open_due(display_email.reply_reminder_due);
    reminder.set_can_remind(sent_here);
    crate::ignored_mail::show_selected(&ReaderRef::main(app), state);
    let allow_remote_images = {
        let state = state.borrow();
        state.allow_remote_images(
            &display_email,
            state.kept.open.images_loaded(display_email.id),
        )
    };
    let shown_id = i64::from(display_email.id);
    let applied = apply_email(
        &ReaderRef::main(app),
        display_email,
        email_renderer,
        use_wgpu,
        allow_remote_images,
    );
    crate::reader_host::shown_again(state, &ReaderRef::main(app));
    // Messages kept open show their messages as they are now.
    let mut state = state.borrow_mut();
    if applied.is_ok()
        && let Some(core) = &state.core
    {
        let end = &email_renderer.borrow().repeated_end;
        core.repeated_ends.shown(shown_id, end.as_ref());
    }
    if kept_messages::paint(app, &mut state) {
        refresh_thread_rows(app, &state);
    }
    applied
}

/// A read of a conversation, by its generation: its row, and the message asked
/// for.
pub(super) type BodyRequest = (u64, (CoreMailSource, MailMessage, Option<i64>));

/// The read the main window's reader waits for: the row, the message asked
/// for, what its list has the row for, and the read's generation.
pub(super) type PendingBody = Cell<Option<(i32, Option<i64>, ListedFor, u64)>>;

/// Asks for the body of row or message `id`, unless that is being read. The
/// same conversation from another list may open on another message, which a
/// read for the list before didn't choose.
pub(super) fn ensure_body(
    state: &InboxState,
    id: i32,
    pending: &PendingBody,
    generation: &Cell<u64>,
    requests: &tokio::sync::watch::Sender<Option<BodyRequest>>,
) {
    let selected_row = selected_row(state);
    let request_matches = selected_row.is_some_and(|row| row.id == id)
        || state
            .conversation_messages
            .iter()
            .any(|message| message.id == id);
    let selected_message_id = if let Some(row) = selected_row.filter(|row| row.id == id) {
        if state.conversation_owner_id == Some(row.id) {
            state
                .conversation_messages
                .get(state.conversation_selected_index)
                .map(|message| i64::from(message.id))
        } else {
            // A restored tab reopens the message it had open.
            state
                .restore_thread_message
                .filter(|(conversation, _)| *conversation == row.id)
                .map(|(_, message)| i64::from(message))
        }
    } else {
        Some(i64::from(id))
    };
    let row = selected_row.filter(|row| request_matches && row.thread_id.is_some());
    if let Some((core, row)) = state.core.as_ref().zip(row) {
        let listed_for = row.listed_for();
        if pending.get().is_some_and(|(active, message, before, _)| {
            (active, message, before) == (row.id, selected_message_id, listed_for)
        }) {
            return;
        }
        let next = generation.get().wrapping_add(1);
        generation.set(next);
        pending.set(Some((row.id, selected_message_id, listed_for, next)));
        let mut row = row.clone();
        row.html = None;
        row.text = None;
        requests.send_replace(Some((next, (core.clone(), row, selected_message_id))));
    } else if pending.get().is_some_and(|(active, ..)| active != id) {
        generation.set(generation.get().wrapping_add(1));
        pending.set(None);
        requests.send_replace(None);
    }
}

/// Whether the conversation the reader shows opens anew from `row`: another
/// list, or a search in the same mailbox, shows it for another message, as
/// Drafts does.
pub(super) fn opens_anew(state: &InboxState, row: &MailMessage) -> bool {
    let searched = !state.query.trim().is_empty();
    state
        .rendered_from
        .is_some_and(|(scope, search, listed_for)| {
            (scope, search) != (state.scope, searched) && listed_for != row.listed_for()
        })
}

/// Keeps the conversation that was loaded for row `id`, the selected one. It
/// shows the message a restored tab had open, else the one the reader shows
/// already, else the one the conversation opens on.
pub(super) fn conversation_loaded(
    state: &mut InboxState,
    id: i32,
    conversation: crate::mail::MailConversation,
) {
    let opening_index = conversation.opening_index();
    let mut messages = conversation.messages;
    let again = state.conversation_owner_id == Some(id);
    let restored = state
        .restore_thread_message
        .take_if(|(conversation, _)| *conversation == id)
        .filter(|_| !again)
        .map(|(_, message)| message);
    let shown = state
        .conversation_messages
        .get(state.conversation_selected_index);
    // Drafts goes on to the next draft once the one shown is sent.
    let next_draft = shown
        .filter(|_| again && lists_draft(state, id))
        .and_then(|shown| next_draft(shown, &messages));
    let selected_message_id = restored
        .or(next_draft)
        .or_else(|| shown.map(|message| message.id));
    // Messages kept open keep their bodies when the same conversation loads
    // again (#435).
    if again {
        kept_messages::keep_bodies(&state.kept, &state.conversation_messages, &mut messages);
    }
    state.conversation_owner_id = Some(id);
    state.conversation_messages = messages;
    state.conversation_selected_index = selected_message_id
        .and_then(|id| {
            state
                .conversation_messages
                .iter()
                .position(|message| message.id == id)
        })
        .unwrap_or(opening_index);
    let any_body_pending = state
        .conversation_messages
        .iter()
        .any(|message| message.body_pending);
    if let Some(row) = state.messages.iter_mut().find(|row| row.id == id) {
        row.body_pending = any_body_pending;
    }
    state
        .expanded_threads
        .sync_from_conversation(id, &state.conversation_messages);
}

/// Whether row `id` is listed for the draft of its conversation.
fn lists_draft(state: &InboxState, id: i32) -> bool {
    state
        .messages
        .iter()
        .any(|row| row.id == id && row.listed_for() == ListedFor::Draft)
}

/// The draft Drafts opens a conversation on: the newest there, before one in
/// another folder.
fn newest_draft(messages: &[MailMessage]) -> Option<i32> {
    let drafts = || messages.iter().rev().filter(|message| message.is_draft());
    drafts()
        .find(|draft| draft.in_drafts)
        .or_else(|| drafts().next())
        .map(|draft| draft.id)
}

/// The draft to go on with once `shown`, a draft when it was read, is sent:
/// what is left of `messages`, its conversation as it is now.
pub(super) fn next_draft(shown: &MailMessage, messages: &[MailMessage]) -> Option<i32> {
    let sent = |message: &MailMessage| message.id == shown.id && !message.is_draft();
    (shown.is_draft() && messages.iter().any(sent))
        .then(|| newest_draft(messages))
        .flatten()
}

/// The message of row `id` that a tab opens again: the one the reader shows.
/// None for the draft that Drafts opens by itself, as that may be sent before.
pub(super) fn message_to_reopen(state: &InboxState, id: i32) -> Option<i32> {
    let messages = &state.conversation_messages;
    let shown = messages.get(state.conversation_selected_index)?.id;
    let by_itself = lists_draft(state, id) && newest_draft(messages) == Some(shown);
    (!by_itself).then_some(shown)
}

pub(super) fn select_thread_message(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    index: i32,
) -> Result<(), String> {
    let index = usize::try_from(index).map_err(|_| "invalid thread message".to_owned())?;
    {
        let mut state = state.borrow_mut();
        if index >= state.conversation_messages.len() || state.conversation_selected_index == index
        {
            return Ok(());
        }
        state.conversation_selected_index = index;
        if let Some(owner) = state.conversation_owner_id
            && state
                .selected_thread_child
                .is_some_and(|(parent, _)| parent == owner)
            && let Some(msg) = state.conversation_messages.get(index)
        {
            state.selected_thread_child = Some((owner, msg.id));
        }
    }
    app.global::<ReaderUi>().set_text_mode(false);
    app.global::<ReaderUi>().set_source_mode(false);
    crate::message_source::hide(&ReaderRef::main(app));
    app.global::<ReaderUi>().set_rendering_info_open(false);
    render_current(app, state, runtime)
}

/// The rows of a conversation. `kept` gives each row's message kept open, if
/// any, in the same order (#435).
pub(super) fn make_thread_rows(
    messages: &[MailMessage],
    selected_index: usize,
    favicon_icons: &HashMap<String, FaviconImages>,
    kept: &[kept_messages::KeptRow],
) -> Vec<ThreadMessageRow> {
    let now = Local::now();
    messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let favicons = favicon_icons.get(&message.domain);
            let favicon = favicons.map(|icons| slint_image(&icons.regular));
            let kept = kept.get(index).cloned().unwrap_or_default();
            ThreadMessageRow {
                index: i32::try_from(index).unwrap_or(i32::MAX),
                sender: crate::mail_render_projection::shown_sender(&message.sender).into(),
                address: flectar_mail_core::link_safety::shown_email(&message.address).into(),
                initials: message.initials.clone().into(),
                avatar_tone: crate::avatar_tone::avatar_tone(&message.address),
                favicon: favicon.clone().unwrap_or_default(),
                favicon_small: favicons
                    .map(|icons| slint_image(&icons.small))
                    .unwrap_or_default(),
                has_favicon: favicon.is_some(),
                preview: display_preview(&message.preview).into(),
                time: message_time(message.date_ms, &now).into(),
                to: message.to.clone().into(),
                unread: message.unread,
                outgoing: message.is_outgoing,
                draft: message.is_unsent_draft(),
                // A body that couldn't be downloaded shows its preview.
                body_pending: message.body_pending && message.body_failure.is_empty(),
                selected: index == selected_index,
                open: kept.layout.open,
                body_aspect: kept.layout.body_aspect,
                body_extra: kept.layout.body_extra,
                aspect_above: kept.layout.aspect_above,
                extra_above: kept.layout.extra_above,
                by_google: kept.by_google,
                width_ratio: kept.width_ratio,
                tiles: kept.tiles,
            }
        })
        .collect()
}

/// Build the conversation's rows again, after a message kept open was
/// painted or changed height.
pub(super) fn refresh_thread_rows(app: &AppWindow, state: &InboxState) {
    let viewport_width = email_viewport_size(&ReaderRef::main(app)).0;
    let kept = kept_messages::rows(state, viewport_width);
    reconcile_model_rows_by(
        &state.conversation_rows,
        make_thread_rows(
            &state.conversation_messages,
            state.conversation_selected_index,
            &state.favicon_icons,
            &kept,
        ),
        |row| row.index,
        PartialEq::eq,
    );
    app.global::<OpenMessages>()
        .set_count(i32::try_from(state.kept.open.count()).unwrap_or(i32::MAX));
}

/// Show a reader the labels of `selected` and the ones its label picker
/// lists, which are those that match `search`, what the picker searches for.
pub(super) fn apply_label_rows(
    host: &ReaderRef,
    labels: &[flectar_mail_core::models::Label],
    selected: Option<&MailMessage>,
    search: &str,
) {
    let picker_rows = make_label_rows(labels, selected, search);
    let chip_rows = selected
        .map(|message| applied_label_rows(labels, &message.labels))
        .unwrap_or_default();
    let ui = host.ui();
    ui.set_selected_mail_label_count(chip_rows.len() as i32);
    // The header strip must only receive rendered chips. Supplying the whole
    // picker catalog and hiding unapplied entries left layout-sized gaps
    // before labels such as "Social".
    show_label_rows(ui.get_mail_labels(), chip_rows, |rows| {
        ui.set_mail_labels(rows)
    });
    show_label_rows(ui.get_mail_label_results(), picker_rows, |rows| {
        ui.set_mail_label_results(rows)
    });
}

/// List the labels that match `search` in the label picker of the main
/// window's reader, which keeps them through the refreshes that follow.
pub(super) fn search_labels(app: &AppWindow, state: &Rc<RefCell<InboxState>>, search: &str) {
    let rows = {
        let mut state = state.borrow_mut();
        state.label_search = search.to_owned();
        let selected = state
            .selected_id
            .and_then(|id| state.messages.iter().find(|message| message.id == id));
        make_label_rows(&state.labels, selected, search)
    };
    app.global::<ReaderUi>()
        .set_mail_label_results(ModelRc::new(VecModel::from(rows)));
}

/// Put `rows` in the list the window has, changing only the rows that
/// differ, or hand it a list when it keeps none yet. A new list builds the
/// chips again, and the reader is laid out and painted again with them,
/// which every refresh of the mail list did while no label changed.
fn show_label_rows(
    shown: ModelRc<MailLabelRow>,
    rows: Vec<MailLabelRow>,
    replace: impl FnOnce(ModelRc<MailLabelRow>),
) {
    match shown.as_any().downcast_ref::<VecModel<MailLabelRow>>() {
        Some(model) => reconcile_model_rows(model, rows, |row| row.id),
        None => replace(ModelRc::new(VecModel::from(rows))),
    }
}

pub(super) fn make_label_rows(
    labels: &[flectar_mail_core::models::Label],
    selected: Option<&MailMessage>,
    query: &str,
) -> Vec<MailLabelRow> {
    let applied = selected
        .map(|message| message.labels.as_slice())
        .unwrap_or_default();
    let mut rows = project_label_rows(labels, applied, selected, query);
    if let Some(message) = selected {
        for row in &mut rows {
            row.account_name = if row.is_global {
                "All accounts".into()
            } else if row.account_id >= 0 {
                message.account.clone().into()
            } else {
                Default::default()
            };
        }
    }
    rows
}

/// The labels that match `query`, but for the ones `selected` can't have:
/// those of other accounts, and those its server keeps when its folders don't
/// let the user label it.
fn project_label_rows(
    labels: &[flectar_mail_core::models::Label],
    applied: &[i64],
    selected: Option<&MailMessage>,
    query: &str,
) -> Vec<MailLabelRow> {
    let query = query.trim().to_lowercase();
    // The keys go by the place among all of these, whatever is searched for.
    let places: HashMap<i64, i32> = selected
        .map(|message| {
            crate::label_keys::by_place(labels, message.account_id, message.rights)
                .map(|label| label.id)
                .zip(1..=9)
                .collect()
        })
        .unwrap_or_default();
    labels
        .iter()
        .filter(|label| {
            selected.is_none_or(|message| {
                crate::label_keys::can_have(label, message.account_id, message.rights)
            })
        })
        .filter(|label| {
            let role = label_role(label);
            query.is_empty()
                || label.name.to_lowercase().contains(&query)
                // A category is also found by the name the window shows.
                || crate::sidebar_model::mailbox_name_matches(role, &query)
        })
        .filter_map(|label| {
            Some(MailLabelRow {
                id: i32::try_from(label.id).ok()?,
                account_id: label
                    .owner_account_id
                    .and_then(|id| i32::try_from(id).ok())
                    .unwrap_or(-1),
                account_name: Default::default(),
                name: label.name.clone().into(),
                display_name: label.name.clone().into(),
                depth: 0,
                has_children: false,
                expanded: true,
                can_create_children: false,
                color: label_color(&label.color),
                applied: applied.contains(&label.id),
                is_auto: label.is_auto,
                is_global: !label.is_auto && label.owner_account_id.is_none(),
                role: label_role(label),
                count: Default::default(),
                // The sidebar tells Gmail's labels (#253).
                gmail: false,
                listing: label_listing(label.list_visibility),
                place: places.get(&label.id).copied().unwrap_or_default(),
            })
        })
        .collect()
}

/// Label rows for a message's own chip list: unlike [`make_label_rows`]
/// (the "apply label" picker, which needs the whole catalog with an
/// `applied` flag per entry for its checkboxes), a chip list only ever
/// shows labels actually on the message, so the catalog is filtered down
/// *before* building rows rather than after.
fn applied_label_rows(
    labels: &[flectar_mail_core::models::Label],
    applied: &[i64],
) -> Vec<MailLabelRow> {
    labels
        .iter()
        .filter(|label| applied.contains(&label.id))
        .filter_map(|label| {
            Some(MailLabelRow {
                id: i32::try_from(label.id).ok()?,
                account_id: label
                    .owner_account_id
                    .and_then(|id| i32::try_from(id).ok())
                    .unwrap_or(-1),
                account_name: Default::default(),
                name: label.name.clone().into(),
                display_name: label.name.clone().into(),
                depth: 0,
                has_children: false,
                expanded: true,
                can_create_children: false,
                color: label_color(&label.color),
                applied: true,
                is_auto: label.is_auto,
                is_global: !label.is_auto && label.owner_account_id.is_none(),
                role: label_role(label),
                count: Default::default(),
                // The sidebar tells Gmail's labels (#253).
                gmail: false,
                listing: label_listing(label.list_visibility),
                place: 0,
            })
        })
        .collect()
}

/// How the sidebar lists a label, as Gmail's label list shows a Gmail label
/// (#253).
fn label_listing(visibility: flectar_mail_core::models::LabelListVisibility) -> LabelListing {
    use flectar_mail_core::models::LabelListVisibility as Visibility;
    match visibility {
        Visibility::Show => LabelListing::Shown,
        Visibility::ShowIfUnread => LabelListing::ShownIfUnread,
        Visibility::Hide => LabelListing::Hidden,
    }
}

fn label_color(value: &str) -> slint::Color {
    value
        .strip_prefix('#')
        .filter(|hex| hex.len() == 6)
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .map(|rgb| {
            slint::Color::from_rgb_u8(
                ((rgb >> 16) & 0xff) as u8,
                ((rgb >> 8) & 0xff) as u8,
                (rgb & 0xff) as u8,
            )
        })
        .unwrap_or_else(|| slint::Color::from_rgb_u8(107, 114, 128))
}

pub(super) fn release_unselected_bodies(messages: &mut [MailMessage], selected: Option<i32>) {
    for message in messages {
        if Some(message.id) != selected {
            message.html = None;
            message.text = None;
            message.body_pending = true;
        }
    }
}

/// The rows the list shows. `open`, the conversation in the reader, stays
/// listed when it stops matching the quick filter, as when opening an unread
/// message marks it read; a refresh then cannot move the selection, which
/// reader actions apply to, onto another row.
pub(super) fn filtered_messages<'a>(
    messages: &'a [MailMessage],
    scope: Scope,
    query: &str,
    search_filter: &str,
    open: Option<i32>,
) -> Vec<&'a MailMessage> {
    let query = query.trim().to_lowercase();
    messages
        .iter()
        .filter(|email| scope_matches(email, scope))
        .filter(|email| {
            Some(email.id) == open
                || match search_filter {
                    "Unread" => email.unread,
                    "Starred" => email.starred,
                    "Has attachments" => email.has_attachments,
                    _ => true,
                }
        })
        .filter(|email| {
            if query.is_empty() {
                return true;
            }
            [
                email.sender.as_str(),
                email.address.as_str(),
                email.subject.as_str(),
                email.preview.as_str(),
                email.account.as_str(),
                email.folder.as_str(),
            ]
            .into_iter()
            .any(|field| field.to_lowercase().contains(&query))
        })
        .collect()
}

/// The open conversation's thread when mail in it changed while another view
/// hid mail, or when hiding mail stopped a read of it. The core tells of a
/// change once, with no reader to take it then, so the reader reads the
/// conversation again when mail shows.
#[derive(Default)]
pub(super) struct ChangedUnseen(Cell<Option<i64>>);

impl ChangedUnseen {
    /// Whether the reader reads the open conversation, of `thread`, again
    /// now. `changed` says an update just changed its mail.
    pub(super) fn read_again(&self, thread: Option<i64>, changed: bool, mail_shown: bool) -> bool {
        if !mail_shown {
            if changed && thread.is_some() {
                self.0.set(thread);
            }
            return false;
        }
        // A conversation opened since then was read as it opened.
        let unseen = self.0.take();
        changed || (thread.is_some() && unseen == thread)
    }

    /// Hiding mail stopped a read of the open conversation, of `thread`.
    pub(super) fn read_stopped(&self, thread: Option<i64>) {
        if thread.is_some() {
            self.0.set(thread);
        }
    }
}

/// The conversation the reader shows, which the list keeps showing; see
/// `filtered_messages`.
pub(super) fn open_conversation(state: &InboxState) -> Option<i32> {
    state.selected_id.filter(|_| !state.preview_closed)
}

/// The conversation whose row a refresh keeps in the list: the one the reader
/// shows, or the one it is to show when it has yet to show any, as in a tab
/// that returned behind Settings.
pub(super) fn kept_conversation(state: &InboxState) -> Option<i32> {
    state.rendered_id.or_else(|| open_conversation(state))
}

/// Take a row listed on its own off the list once the reader shows another
/// conversation or none: it was there for the reader alone, and the rows
/// before it are not loaded.
fn release_detached_row(state: &mut InboxState) {
    let open = open_conversation(state);
    state
        .messages
        .pop_if(|row| row.detached && Some(row.id) != open);
}

pub(super) fn scope_matches(email: &MailMessage, scope: Scope) -> bool {
    let in_mailbox = |mailbox: StandardMailbox| match mailbox {
        StandardMailbox::Starred => email.starred,
        mailbox => email.folder == mailbox.label(),
    };
    match scope {
        Scope::Unified(mailbox) => in_mailbox(mailbox),
        Scope::Account {
            account_id,
            mailbox,
        } => email.account_id == account_id && in_mailbox(mailbox),
        Scope::Label { id, .. } => email.labels.contains(&id),
        // These scopes are filtered by the core query before projection. Their
        // stable route/folder ids are intentionally not duplicated in every UI
        // row.
        Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled | Scope::Folder(_) => {
            true
        }
    }
}

// Compare visible contents: empty Slint images are not reflexively equal,
// and freshly projected label models have different identities.
pub(super) fn same_email_row(a: &EmailRow, b: &EmailRow) -> bool {
    a.id == b.id
        && a.avatar_tone == b.avatar_tone
        && a.account_id == b.account_id
        && a.account == b.account
        && a.account_color == b.account_color
        && a.account_profile == b.account_profile
        && a.show_account_marker == b.show_account_marker
        && a.folder == b.folder
        && a.sender == b.sender
        && a.address == b.address
        && a.initials == b.initials
        && a.has_favicon == b.has_favicon
        && a.subject == b.subject
        && a.preview == b.preview
        && a.time == b.time
        && a.to_others == b.to_others
        && a.recipient == b.recipient
        && a.size == b.size
        && a.mailbox == b.mailbox
        && a.mailbox_role == b.mailbox_role
        && a.unread == b.unread
        && a.starred == b.starred
        && a.has_attachments == b.has_attachments
        && a.has_replied == b.has_replied
        && a.reply_due == b.reply_due
        && a.ignored == b.ignored
        && a.high_importance == b.high_importance
        && a.message_count == b.message_count
        && a.counts_unsent == b.counts_unsent
        && a.label_summary == b.label_summary
        && a.label_categories.iter().eq(b.label_categories.iter())
        && a.account_uses_labels == b.account_uses_labels
        && a.verification_code == b.verification_code
        && a.attachment == b.attachment
        && a.attachment_total == b.attachment_total
        && a.limits == b.limits
        && a.selected == b.selected
        && a.checked == b.checked
        && (!a.has_favicon || (a.favicon == b.favicon && a.favicon_small == b.favicon_small))
        && a.labels.iter().eq(b.labels.iter())
}

pub(super) fn make_rows<M: std::borrow::Borrow<MailMessage>>(
    messages: &[M],
    selected_id: Option<i32>,
    checked_ids: &HashSet<i32>,
    favicon_icons: &HashMap<String, FaviconImages>,
    labels: &[flectar_mail_core::models::Label],
    account_presentation: &AccountPresentationSettings,
) -> Vec<EmailRow> {
    let now = Local::now();
    messages
        .iter()
        .map(|email| {
            let email = std::borrow::Borrow::borrow(email);
            let favicons = favicon_icons.get(&email.domain);
            let favicon = favicons.map(|icons| slint_image(&icons.regular));
            let favicon_small = favicons.map(|icons| slint_image(&icons.small));
            let profile = account_presentation.profile(email.account_id);
            let details = email.details.as_ref();
            let mailbox = details.map(|details| details.folder.as_str());
            EmailRow {
                id: email.id,
                account_id: i32::try_from(email.account_id).unwrap_or(-1),
                account: email.account.as_str().into(),
                account_color: account_presentation.marker_color(email.account_id),
                account_profile: profile
                    .map(|profile| profile.name.clone())
                    .unwrap_or_default()
                    .into(),
                show_account_marker: account_presentation.show_markers,
                folder: email.folder.clone().into(),
                sender: email.sender.clone().into(),
                address: email.address.clone().into(),
                initials: email.initials.clone().into(),
                avatar_tone: crate::avatar_tone::avatar_tone(&email.address),
                favicon: favicon.clone().unwrap_or_default(),
                favicon_small: favicon_small.unwrap_or_default(),
                has_favicon: favicon.is_some(),
                subject: email.subject.clone().into(),
                preview: display_preview(&email.preview).into(),
                // In the Snoozed view, when it comes back; in the Scheduled
                // view, when it goes out.
                time: match email.snoozed_until.or(email.send_at) {
                    Some(upcoming) => upcoming_time(upcoming, &now),
                    None => mail_list_time(email.date_ms, &now),
                }
                .into(),
                to_others: email.to_others,
                recipient: details
                    .map(|details| details.recipients.as_str())
                    .unwrap_or_default()
                    .into(),
                size: details
                    .and_then(|details| details.size)
                    .map(crate::number_format::bytes)
                    .unwrap_or_default()
                    .into(),
                mailbox: mailbox.unwrap_or_default().into(),
                mailbox_role: mailbox
                    .filter(|_| details.is_some_and(|details| details.standard_folder))
                    .and_then(StandardMailbox::from_label)
                    .map_or(MailboxRole::None, StandardMailbox::role),
                unread: email.unread,
                starred: email.starred,
                has_attachments: email.has_attachments,
                has_replied: email.has_replied,
                reply_due: email.reply_reminder_due,
                ignored: crate::ignored_mail::is_ignored(email),
                high_importance: email.high_importance,
                message_count: i32::try_from(email.message_count)
                    .unwrap_or(i32::MAX)
                    .max(1),
                counts_unsent: email.in_drafts || email.in_scheduled,
                label_summary: label_summary(&email.labels, labels).into(),
                label_categories: ModelRc::new(VecModel::from(label_categories(
                    &email.labels,
                    labels,
                ))),
                labels: ModelRc::new(VecModel::from(applied_label_rows(labels, &email.labels))),
                account_uses_labels: email.account_uses_labels,
                verification_code: email.verification_code.clone().unwrap_or_default().into(),
                verification_code_spelled: email
                    .verification_code
                    .as_deref()
                    .map(spelled)
                    .unwrap_or_default()
                    .into(),
                attachment: email
                    .first_attachment
                    .as_ref()
                    .map(crate::attachment_controller::list_attachment)
                    .unwrap_or_default(),
                attachment_total: i32::try_from(email.attachment_total).unwrap_or(i32::MAX),
                limits: crate::mail_limits::of(email),
                selected: Some(email.id) == selected_id,
                checked: checked_ids.contains(&email.id),
            }
        })
        .collect()
}

/// One character at a time, so "482913" is read as digits rather than as a
/// number in the hundreds of thousands.
fn spelled(code: &str) -> String {
    code.chars().map(String::from).collect::<Vec<_>>().join(" ")
}

/// The time or date beside a mail list row. Yesterday's mail shows its time
/// too, since the list's date sections name the day.
fn mail_list_time(date_ms: i64, now: &chrono::DateTime<Local>) -> String {
    message_time_label(date_ms, now, false)
}

/// When snoozed mail comes back or a scheduled draft goes out, short enough
/// for a list row: a time today, a weekday and a time within the week, and
/// otherwise a date and a time, with the year once it is another.
pub(super) fn upcoming_time(at_ms: i64, now: &chrono::DateTime<Local>) -> String {
    let Some(at) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(at_ms)
        .map(|at| at.with_timezone(&Local))
    else {
        return String::new();
    };
    let formats = date_format::current();
    let days = at
        .date_naive()
        .signed_duration_since(now.date_naive())
        .num_days();
    match days {
        0 => formats.time(at.hour(), at.minute()),
        1..=6 => formats.day_at_time(
            formats.weekday(at.weekday().num_days_from_monday(), true),
            &formats.time(at.hour(), at.minute()),
        ),
        _ if at.year() == now.year() => {
            formats.date_time(DateStyle::ShortDayMonth, at.naive_local())
        }
        _ => formats.date_time(DateStyle::Short, at.naive_local()),
    }
}

/// The longest texts of [`mail_list_time`], or `ahead` of [`upcoming_time`],
/// one in each line. Which month and which half of the day is the widest
/// depends on the language and the font, so all of them are here, and any
/// digit can be the widest.
pub(super) fn longest_list_times(ahead: bool) -> String {
    let formats = date_format::current();
    let mut texts = BTreeSet::new();
    for month in 1..=12 {
        let date = chrono::NaiveDate::from_ymd_opt(2020, month, 20).expect("a date");
        for style in [DateStyle::ShortDayMonth, DateStyle::Short] {
            if ahead {
                for hour in [10, 22] {
                    let at = date.and_hms_opt(hour, 0, 0).expect("a time");
                    texts.insert(formats.date_time(style, at));
                }
            } else {
                texts.insert(formats.date(style, date));
            }
        }
    }
    texts.extend([10, 22].map(|hour| formats.time(hour, 0)));
    in_the_widest_digits(texts)
}

/// These texts, each line with all of its digits the same.
pub(super) fn in_the_widest_digits(texts: impl IntoIterator<Item = String>) -> String {
    let lines: BTreeSet<_> = texts
        .into_iter()
        .flat_map(|text| {
            ["0", "4", "8"].map(|digit| text.replace(|c: char| c.is_ascii_digit(), digit))
        })
        .collect();
    Vec::from_iter(lines).join("\n")
}

/// The time or date in a conversation's message headers.
pub(super) fn message_time(date_ms: i64, now: &chrono::DateTime<Local>) -> String {
    message_time_label(date_ms, now, true)
}

fn message_time_label(date_ms: i64, now: &chrono::DateTime<Local>, name_yesterday: bool) -> String {
    let Some(date) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(date_ms)
        .filter(|_| date_ms > 0)
        .map(|date| date.with_timezone(&Local))
    else {
        return String::new();
    };
    let formats = date_format::current();
    let days = now
        .date_naive()
        .signed_duration_since(date.date_naive())
        .num_days();
    match days {
        1 if name_yesterday => formats.yesterday().to_owned(),
        0 | 1 => formats.time(date.hour(), date.minute()),
        _ if date.year() == now.year() => formats.date(DateStyle::ShortDayMonth, date.date_naive()),
        _ => formats.date(DateStyle::Short, date.date_naive()),
    }
}

/// The names of a conversation's labels that are not automatic categories,
/// which the window names itself; see [`label_categories`].
fn label_summary(ids: &[i64], labels: &[flectar_mail_core::models::Label]) -> String {
    labels
        .iter()
        .filter(|label| ids.contains(&label.id) && label_category(label).is_none())
        .map(|label| label.name.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The automatic categories among a conversation's labels, once each.
fn label_categories(ids: &[i64], labels: &[flectar_mail_core::models::Label]) -> Vec<MailboxRole> {
    let mut roles = Vec::new();
    for category in labels
        .iter()
        .filter(|label| ids.contains(&label.id))
        .filter_map(label_category)
    {
        let role = category_role(category);
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles
}

type SenderImage = (std::sync::Weak<[u8]>, u32, u32, Image, usize);
thread_local! { static SENDER_IMAGES: RefCell<std::collections::VecDeque<SenderImage>> = const { RefCell::new(std::collections::VecDeque::new()) }; }

/// Under memory pressure: drop the cached sender images. Rows on screen keep
/// theirs, and the next selection builds them again from the icon pixels.
pub(super) fn release_sender_images() {
    SENDER_IMAGES.with_borrow_mut(|images| images.clear());
}

pub(super) fn slint_image(icon: &FaviconImage) -> Image {
    // Cloning source RGBA and reconstructing Slint images on every selection
    // invalidates otherwise identical model rows and repeats texture uploads.
    SENDER_IMAGES.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.retain(|entry| entry.0.strong_count() > 0);
        if let Some(index) = cache.iter().position(|entry| {
            entry.1 == icon.width
                && entry.2 == icon.height
                && entry
                    .0
                    .upgrade()
                    .is_some_and(|pixels| Arc::ptr_eq(&pixels, &icon.pixels))
        }) {
            let entry = cache.remove(index).unwrap();
            let image = entry.3.clone();
            cache.push_back(entry);
            return image;
        }
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &icon.pixels,
            icon.width,
            icon.height,
        );
        let image = Image::from_rgba8(pixels);
        const BUDGET: usize = 4 * 1024 * 1024;
        if icon.pixels.len() <= BUDGET {
            let mut bytes = cache.iter().map(|entry| entry.4).sum::<usize>();
            while cache.len() >= 128 || bytes + icon.pixels.len() > BUDGET {
                if let Some(entry) = cache.pop_front() {
                    bytes -= entry.4;
                } else {
                    break;
                }
            }
            cache.push_back((
                Arc::downgrade(&icon.pixels),
                icon.width,
                icon.height,
                image.clone(),
                icon.pixels.len(),
            ));
        }
        image
    })
}

pub(super) fn apply_selected_favicon(host: &ReaderRef, icons: Option<&FaviconImages>) {
    let ui = host.ui();
    ui.set_selected_has_favicon(icons.is_some());
    ui.set_selected_favicon(
        icons
            .map(|icons| slint_image(&icons.regular))
            .unwrap_or_default(),
    );
}

pub(super) fn refresh_rows_only(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    if mail_work::keeps_shown(&state.borrow()) {
        refresh_sidebar(state);
        return;
    }
    release_detached_row(&mut state.borrow_mut());
    let (
        selected_id,
        checked_ids,
        selected_email,
        projected_rows,
        list_projection,
        neighbors,
        visible_domains,
        email_rows,
        mail_list_entries,
        labels,
        favicon_icons,
    ) = {
        let state = state.borrow();
        let messages = filtered_messages(
            &state.messages,
            state.scope,
            if state.using_core { "" } else { &state.query },
            &state.search_filter,
            open_conversation(&state),
        );
        let visible_count = if state.using_core {
            messages.len()
        } else {
            paged_visible_count(state.page, messages.len())
        };
        let visible = &messages[..visible_count];
        let selected_id = if state.preview_closed {
            None
        } else {
            state
                .selected_id
                .filter(|id| visible.iter().any(|email| email.id == *id))
                .or_else(|| visible.first().map(|email| email.id))
        };
        let visible_ids = visible.iter().map(|message| message.id).collect::<HashSet<_>>();
        let checked_ids = state.checked_rows(&visible_ids);
        let selected_email = selected_id
            .and_then(|id| visible.iter().find(|email| email.id == id))
            .map(|email| (**email).clone());
        let projected_rows = make_rows(
            visible,
            selected_id,
            &checked_ids,
            &state.favicon_icons,
            &state.labels,
            &state.account_presentation,
        );
        let list_projection = project_mail_list(
            visible,
            &projected_rows,
            &state.mail_groups,
            state.query.trim().is_empty() && app.get_group_mail_by_date(),
            state.list_order,
            Local::now(),
            date_format::current().first_weekday(),
        );
        let (expanded_children, child_domains) = build_expanded_children(&state, visible);
        let mut list_projection = expand_thread_entries(
            list_projection,
            &expanded_children,
            state.selected_thread_child,
        );
        add_server_only_note(
            &mut list_projection,
            state.server_only_note(),
            state.list_order,
        );
        server_search::add_row(&mut list_projection, &state);
        add_earlier_row(&mut list_projection, state.window_start);
        let mut domains = icon_domains(visible.iter().copied());
        domains.extend(child_domains);
        (
            selected_id,
            checked_ids,
            selected_email,
            projected_rows,
            list_projection,
            adjacent_message_ids(visible, selected_id),
            domains,
            Rc::clone(&state.email_rows),
            Rc::clone(&state.mail_list_entries),
            state.labels.clone(),
            state.favicon_icons.clone(),
        )
    };
    {
        let mut state = state.borrow_mut();
        state.selected_id = selected_id;
        state.checked_ids.clone_from(&checked_ids);
    }
    let shown = projected_rows.len();
    reconcile_model_rows_by(
        &email_rows,
        projected_rows,
        |row| row.id,
        same_email_row,
    );
    reconcile_model_rows_by(
        &mail_list_entries,
        list_projection,
        mail_list_entry_key,
        same_mail_list_entry,
    );
    server_search::show(app, &state.borrow());
    crate::whole_list::show(app, state, shown);
    // The rows next to the open one change with the list.
    app.set_previous_email_id(neighbors.0);
    app.set_next_email_id(neighbors.1);
    refresh_sidebar(state);
    // While a newly selected message waits to be shown, the reader keeps
    // showing the previous one, and `show_selected` brings the rest.
    if OPENING.get().is_none() {
        show_selected_labels(app, &state.borrow(), &labels, selected_email.as_ref());
        // An open scheduled draft shows how a send tried since it opened went.
        let reader = ReaderRef::main(app);
        if let Some(email) = selected_email.as_ref()
            && !reader.send_later().get_open_send_time().is_empty()
        {
            project_send_later(&reader, email);
        }
        let selected_domain = selected_email.as_ref().map(|email| {
            let state = state.borrow();
            if state.conversation_owner_id == selected_id {
                state
                    .conversation_messages
                    .get(state.conversation_selected_index)
                    .map(|message| message.domain.clone())
                    .unwrap_or_else(|| email.domain.clone())
            } else {
                email.domain.clone()
            }
        });
        let selected_icon = selected_domain
            .as_deref()
            .and_then(|domain| favicon_icons.get(domain));
        apply_selected_favicon(&ReaderRef::main(app), selected_icon);
        let conversation_projection = {
            let state = state.borrow();
            (state.conversation_owner_id == selected_id && !state.conversation_messages.is_empty())
                .then(|| {
                    let viewport_width = email_viewport_size(&ReaderRef::main(app)).0;
                    let kept = kept_messages::rows(&state, viewport_width);
                    (
                        make_thread_rows(
                            &state.conversation_messages,
                            state.conversation_selected_index,
                            &favicon_icons,
                            &kept,
                        ),
                        Rc::clone(&state.conversation_rows),
                    )
                })
        };
        if let Some((thread_rows, rows)) = conversation_projection {
            reconcile_model_rows_by(&rows, thread_rows, |row| row.index, PartialEq::eq);
        }
    }
    schedule_favicon_fetches(app, state, runtime, &visible_domains);
    // Conversation windows show the labels the list's rows have now.
    #[cfg(desktop)]
    crate::reader_window::list_changed();
}

/// Rebuilds the mail text the date formats produce, after the language or the
/// time format changed.
pub(super) fn refresh_message_dates(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    refresh_rows_only(app, state, runtime);
    crate::list_columns::show(app, &state.borrow());
    let date_ms = {
        let state = state.borrow();
        state.selected_id.and_then(|id| {
            (state.conversation_owner_id == Some(id))
                .then(|| {
                    state
                        .conversation_messages
                        .get(state.conversation_selected_index)
                })
                .flatten()
                .or_else(|| state.messages.iter().find(|message| message.id == id))
                .map(|message| message.date_ms)
        })
    };
    if let Some(date_ms) = date_ms {
        app.global::<ReaderUi>()
            .set_selected_time(message_time(date_ms, &Local::now()).into());
    }
}

pub(super) fn refresh_list_metadata(app: &AppWindow, state: &Rc<RefCell<InboxState>>) {
    if mail_work::keeps_shown(&state.borrow()) {
        refresh_sidebar(state);
        return;
    }
    let (can_load_more, query, scope, search_filter, inbox_count) = {
        let state = state.borrow();
        let can_load_more = if state.using_core {
            state.next_cursor.is_some()
        } else {
            let total = filtered_messages(
                &state.messages,
                state.scope,
                &state.query,
                &state.search_filter,
                open_conversation(&state),
            )
            .len();
            paged_visible_count(state.page, total) < total
        };
        (
            can_load_more,
            state.query.clone(),
            state.scope,
            state.search_filter.clone(),
            state.inbox_count,
        )
    };

    refresh_sidebar(state);
    saved_searches::show(app, &state.borrow());
    let title = list_title(&state.borrow());
    show_list_title(app, &title);
    show_open_folder_refusal(app, &state.borrow());
    app.set_mail_spans_accounts(state.borrow().view_spans_accounts());
    crate::mail_limits::show_trash(app, &state.borrow());
    app.global::<SnoozeUi>().set_view(scope == Scope::Snoozed);
    app.global::<SwipeSettings>()
        .set_own_folder(matches!(scope, Scope::Folder(_)));
    app.set_mail_oldest_first(state.borrow().list_order == ListOrder::OldestFirst);
    crate::list_columns::show(app, &state.borrow());
    app.set_selected_scope(scope.into());
    // New mail starts from the account the view shows (#571).
    crate::account_controller::prefer_shown_compose_account(app, &state.borrow());
    app.set_search_query(query.clone().into());
    app.set_unified_count(sidebar_badge_text(inbox_count).into());
    app.set_search_filter(search_filter.into());
    app.set_can_load_more(can_load_more);
    state.borrow().queue_warm_start_update();
}

pub(super) fn sidebar_badge_text(count: usize) -> String {
    if count > 0 {
        count.to_string()
    } else {
        String::new()
    }
}

/// The domains whose icons `messages` show, but for mail in Spam and from
/// blocked senders.
fn icon_domains<'a>(messages: impl IntoIterator<Item = &'a MailMessage>) -> Vec<String> {
    messages
        .into_iter()
        .filter(|message| !message.in_spam && !message.unwanted && !message.sender_blocked)
        .map(|message| message.domain.clone())
        .collect()
}

pub(super) fn schedule_favicon_fetches(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
    visible_domains: &[String],
) {
    let pixel_sides = (
        physical_pixel_side(SENDER_AVATAR_SMALL_SIDE, app.window().scale_factor()),
        physical_pixel_side(SENDER_AVATAR_REGULAR_SIDE, app.window().scale_factor()),
    );
    let (loader, tx, pending_count, generation) = {
        let mut state = state.borrow_mut();
        // Fetching a spam sender's icon would tell the icon service, and
        // through it whoever watches, which spam the user looked at. Such
        // mail outside the Spam folder is left out by `icon_domains`.
        if !state.remote_images_enabled || is_spam_scope(state.scope) {
            return;
        }
        if state.favicon_pixel_sides != pixel_sides {
            state.favicon_pixel_sides = pixel_sides;
            state.favicon_generation = state.favicon_generation.wrapping_add(1);
            state.favicon_icons.clear();
            state.favicon_pending.clear();
            state.favicon_missing.clear();
        }
        (
            state.favicon_loader.clone(),
            state.favicon_tx.clone(),
            state.favicon_pending.len(),
            state.favicon_generation,
        )
    };
    let Some(loader) = loader else {
        return;
    };
    let slots = FAVICON_CONCURRENCY.saturating_sub(pending_count);
    if slots == 0 {
        return;
    }

    let conversation_domains = icon_domains(&state.borrow().conversation_messages);
    let mut to_fetch = Vec::new();
    {
        let mut state = state.borrow_mut();
        let mut domains = HashSet::new();
        for domain in visible_domains
            .iter()
            .map(String::as_str)
            .chain(conversation_domains.iter().map(String::as_str))
            .filter(|domain| !domain.is_empty())
        {
            if to_fetch.len() >= slots || !domains.insert(domain.to_owned()) {
                continue;
            }
            if state.favicon_icons.contains_key(domain)
                || state.favicon_missing.contains(domain)
                || state.favicon_pending.contains(domain)
                || state
                    .favicon_retry
                    .get(domain)
                    .is_some_and(|retry| retry.retry_at > std::time::Instant::now())
            {
                continue;
            }
            let domain = domain.to_owned();
            state.favicon_pending.insert(domain.clone());
            to_fetch.push(domain);
        }
    }

    for domain in to_fetch {
        let loader = loader.clone();
        let tx = tx.clone();
        runtime.spawn(async move {
            let result = loader.load(&domain, pixel_sides.0, pixel_sides.1).await;
            let _ = tx
                .send(FaviconUpdate {
                    domain,
                    pixel_sides,
                    generation,
                    result,
                })
                .await;
        });
    }
}

pub(super) fn schedule_profile_avatar_fetches(
    app: &AppWindow,
    state: &Rc<RefCell<InboxState>>,
    runtime: &tokio::runtime::Handle,
) {
    let pixel_sides = (
        physical_pixel_side(ACCOUNT_AVATAR_SMALL_SIDE, app.window().scale_factor()),
        physical_pixel_side(ACCOUNT_AVATAR_REGULAR_SIDE, app.window().scale_factor()),
    );
    let (loader, tx, to_fetch) = {
        let mut state = state.borrow_mut();
        if state.profile_avatar_pixel_sides != pixel_sides {
            state.profile_avatar_pixel_sides = pixel_sides;
            state.profile_avatar_images.clear();
            state.profile_avatar_pending.clear();
            state.profile_avatar_missing.clear();
        }
        let Some(loader) = state.profile_avatar_loader.clone() else {
            return;
        };
        let slots = FAVICON_CONCURRENCY.saturating_sub(state.profile_avatar_pending.len());
        let candidates = state
            .connected_accounts
            .iter()
            .filter_map(|account| {
                account
                    .avatar_url
                    .as_ref()
                    .map(|source_url| (account.id, source_url.clone()))
            })
            .collect::<Vec<_>>();
        let mut to_fetch = Vec::new();
        for (account_id, source_url) in candidates {
            if to_fetch.len() >= slots {
                break;
            }
            if state.profile_avatar_images.contains_key(&account_id)
                || state.profile_avatar_pending.contains(&account_id)
                || state.profile_avatar_missing.contains(&account_id)
            {
                continue;
            }
            state.profile_avatar_pending.insert(account_id);
            to_fetch.push((account_id, source_url));
        }
        (loader, state.profile_avatar_tx.clone(), to_fetch)
    };

    for (account_id, source_url) in to_fetch {
        let loader = loader.clone();
        let tx = tx.clone();
        runtime.spawn(async move {
            let images = loader.load(&source_url, pixel_sides.0, pixel_sides.1).await;
            let _ = tx
                .send(ProfileAvatarUpdate {
                    account_id,
                    source_url,
                    pixel_sides,
                    images,
                })
                .await;
        });
    }
}

pub(super) fn make_mailbox_rows(
    mailboxes: &[MailboxEntry],
    avatars: &HashMap<i64, ProfileAvatarImages>,
    labels: &[flectar_mail_core::models::Label],
    collapsed_folder_ids: &HashSet<i64>,
    exclude_spam_trash_from_account_unread: bool,
) -> Vec<MailboxRow> {
    // Index label colors once; matching every folder against the entire label
    // catalog makes large provider trees unnecessarily quadratic.
    let mut label_colors = HashMap::new();
    for label in labels {
        label_colors
            .entry((label.owner_account_id, label.name.to_ascii_lowercase()))
            .or_insert_with(|| label_color(&label.color));
    }
    let parents = mailboxes
        .iter()
        .filter(|mailbox| mailbox.folder_id >= 0)
        .map(|mailbox| (mailbox.folder_id, mailbox.parent_folder_id))
        .collect::<HashMap<_, _>>();
    // A collapsed row adds what it hides to its own badge, as in Thunderbird:
    // a folder its subfolders, an account all its folders. Starred lists mail
    // of other folders and Drafts counts drafts, so neither adds to its
    // account. Spam and Trash add unless the user leaves them out.
    let mut hidden = HashMap::<i64, u32>::new();
    let mut account_totals = HashMap::<i64, u32>::new();
    for mailbox in mailboxes
        .iter()
        .filter(|mailbox| !mailbox.is_account && mailbox.count > 0)
    {
        let contribution = match mailbox.scope {
            Some(Scope::Account {
                mailbox: StandardMailbox::Starred | StandardMailbox::Drafts,
                ..
            }) => 0,
            Some(Scope::Account {
                mailbox: StandardMailbox::Spam | StandardMailbox::Trash,
                ..
            }) if exclude_spam_trash_from_account_unread => 0,
            _ if exclude_spam_trash_from_account_unread => {
                mailbox.count.saturating_sub(mailbox.spam_trash_overlap)
            }
            _ => mailbox.count,
        };
        let total = account_totals.entry(mailbox.account_id).or_default();
        *total = total.saturating_add(contribution);
        let mut parent = mailbox.parent_folder_id;
        // Broken provider data can loop; no real chain is longer than this.
        for _ in 0..mailboxes.len() {
            if parent < 0 {
                break;
            }
            let total = hidden.entry(parent).or_default();
            *total = total.saturating_add(mailbox.count);
            parent = parents.get(&parent).copied().unwrap_or(-1);
        }
    }
    mailboxes
        .iter()
        .filter(|mailbox| {
            if collapsed_folder_ids.is_empty() {
                return true;
            }
            let mut parent = mailbox.parent_folder_id;
            let mut visited = HashSet::new();
            while parent >= 0 && visited.insert(parent) {
                if collapsed_folder_ids.contains(&parent) {
                    return false;
                }
                parent = parents.get(&parent).copied().unwrap_or(-1);
            }
            true
        })
        .map(|mailbox| {
            let avatar = mailbox
                .is_account
                .then(|| avatars.get(&mailbox.account_id))
                .flatten();
            let custom_color = (!mailbox.is_account)
                .then(|| {
                    label_colors
                        .get(&(Some(mailbox.account_id), mailbox.label.to_ascii_lowercase()))
                        .or_else(|| label_colors.get(&(None, mailbox.label.to_ascii_lowercase())))
                        .copied()
                })
                .flatten();
            MailboxRow {
                account_id: i32::try_from(mailbox.account_id).unwrap_or(-1),
                folder_id: i32::try_from(mailbox.folder_id).unwrap_or(-1),
                parent_folder_id: i32::try_from(mailbox.parent_folder_id).unwrap_or(-1),
                depth: i32::try_from(mailbox.depth).unwrap_or(i32::MAX),
                has_children: mailbox.has_children,
                expanded: !collapsed_folder_ids.contains(&mailbox.folder_id),
                role: mailbox
                    .scope
                    .filter(|_| mailbox.is_standard)
                    .map_or(MailboxRole::None, Scope::mailbox_role),
                is_selectable: mailbox.is_selectable,
                no_adding: !mailbox.mail_rights.add,
                no_removing: !mailbox.mail_rights.remove,
                no_marking: !mailbox.mail_rights.mark_read,
                can_create_children: mailbox.can_create_children,
                can_rename: mailbox.can_rename,
                can_delete: mailbox.can_delete,
                can_hide: mailbox.can_hide,
                label: mailbox.label.clone().into(),
                scope: mailbox.scope.map(slint::SharedString::from).unwrap_or_default(),
                context: mailbox.context.clone().into(),
                detail: mailbox.detail.clone().into(),
                avatar: mailbox.avatar.clone().into(),
                avatar_image: avatar
                    .map(|images| slint_image(&images.small))
                    .unwrap_or_default(),
                has_avatar: avatar.is_some(),
                avatar_tone: if mailbox.is_account {
                    crate::avatar_tone::avatar_tone(&mailbox.detail)
                } else {
                    -1
                },
                is_account: mailbox.is_account,
                count: sidebar_badge_text(if mailbox.is_account {
                    account_totals
                        .get(&mailbox.account_id)
                        .copied()
                        .unwrap_or(0)
                } else if mailbox.has_children && collapsed_folder_ids.contains(&mailbox.folder_id)
                {
                    mailbox
                        .count
                        .saturating_add(hidden.get(&mailbox.folder_id).copied().unwrap_or(0))
                } else {
                    mailbox.count
                } as usize)
                .into(),
                color: custom_color.unwrap_or_default(),
                has_custom_color: custom_color.is_some(),
                // The sidebar sets each account's status, and whether its
                // menu adds shared mailboxes, and each folder's refusal.
                status: AccountStatus::default(),
                refused: Default::default(),
                opens_shared_mailboxes: false,
                favorite: false,
            }
        })
        .collect()
}

/// What a mail list, or a tab, is called.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum MailTitle {
    /// A standard mailbox. The window names it in its own language, after
    /// the name of its account unless the mailbox spans every account or the
    /// account has no name, as with mail kept on this device.
    Mailbox { scope: Scope, account: String },
    /// An automatic category of the Inbox that still has the name the app
    /// gave it, which the window names in its own language like a mailbox. A
    /// category given a name of its own is a [`MailTitle::Text`].
    Category(Category),
    /// A name from the mail itself: a folder's, label's or saved search's, or
    /// a conversation's subject. An empty one names the workspace instead.
    Text(String),
}

impl Default for MailTitle {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

impl MailTitle {
    /// The parts the window shows: the standard mailbox, or else the text.
    pub(crate) fn ui(&self) -> (MailboxTitle, slint::SharedString) {
        match self {
            Self::Mailbox { scope, account } => (
                MailboxTitle {
                    role: scope.mailbox_role(),
                    account: account.as_str().into(),
                    unified: matches!(scope, Scope::Unified(_)),
                },
                slint::SharedString::default(),
            ),
            Self::Category(category) => (
                MailboxTitle {
                    role: category_role(*category),
                    account: slint::SharedString::default(),
                    unified: false,
                },
                slint::SharedString::default(),
            ),
            Self::Text(text) => (MailboxTitle::default(), text.as_str().into()),
        }
    }
}

/// What the mail list is called: the saved search it shows, or else its
/// mailbox, folder or label.
pub(super) fn list_title(state: &InboxState) -> MailTitle {
    match saved_searches::selected(state) {
        Some(saved) => MailTitle::Text(saved.name.clone()),
        None => scope_title(state.scope, &state.mailboxes, &state.labels),
    }
}

fn show_list_title(app: &AppWindow, title: &MailTitle) {
    let (mailbox, text) = title.ui();
    app.set_selected_scope_mailbox(mailbox);
    app.set_selected_scope_title(text);
}

/// The folder the list shows, with what the server said when it last turned
/// down the folder's sync, if it did (#979). Lists of more than one folder
/// have none.
fn open_folder_refusal<'a>(
    scope: Scope,
    mailboxes: &[MailboxEntry],
    refusals: &'a HashMap<i64, String>,
) -> Option<(i64, &'a str)> {
    let folder_id = mailboxes
        .iter()
        .find(|mailbox| {
            !mailbox.is_account && mailbox.folder_id >= 0 && mailbox.scope == Some(scope)
        })?
        .folder_id;
    refusals
        .get(&folder_id)
        .map(|reply| (folder_id, reply.as_str()))
}

/// Tells the strip over the list what the server said when it last turned
/// down the sync of the folder the list shows, if it did.
fn show_open_folder_refusal(app: &AppWindow, state: &InboxState) {
    let (folder_id, reply) =
        open_folder_refusal(state.scope, &state.mailboxes, &state.folder_refusals)
            .unwrap_or((-1, ""));
    let refusals = app.global::<FolderRefusals>();
    refusals.set_folder_id(i32::try_from(folder_id).unwrap_or(-1));
    refusals.set_reply(reply.into());
}

pub(super) fn scope_title(
    scope: Scope,
    mailboxes: &[MailboxEntry],
    labels: &[flectar_mail_core::models::Label],
) -> MailTitle {
    let entry = || mailboxes.iter().find(|entry| entry.scope == Some(scope));
    match scope {
        Scope::Unified(_) | Scope::Important | Scope::Other | Scope::Snoozed | Scope::Scheduled => {
            MailTitle::Mailbox {
                scope,
                account: String::new(),
            }
        }
        // Local mail's mailboxes have no account to name.
        Scope::Account { .. } => MailTitle::Mailbox {
            scope,
            account: entry()
                .map(|entry| entry.context.clone())
                .unwrap_or_default(),
        },
        Scope::Folder(_) => {
            MailTitle::Text(entry().map_or_else(|| "Folder".into(), |entry| entry.label.clone()))
        }
        Scope::Label { id, .. } => match labels.iter().find(|label| label.id == id) {
            Some(label) => label_category(label)
                .map_or_else(|| MailTitle::Text(label.name.clone()), MailTitle::Category),
            None => MailTitle::Text("Label".into()),
        },
    }
}

fn is_spam_scope(scope: Scope) -> bool {
    matches!(
        scope,
        Scope::Unified(StandardMailbox::Spam)
            | Scope::Account {
                mailbox: StandardMailbox::Spam,
                ..
            }
    )
}

pub(super) fn is_trash_scope(scope: Scope) -> bool {
    matches!(
        scope,
        Scope::Unified(StandardMailbox::Trash)
            | Scope::Account {
                mailbox: StandardMailbox::Trash,
                ..
            }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail_scope::LabelKind;

    #[test]
    fn the_note_on_mail_only_on_the_server_is_at_the_lists_old_end() {
        let row = |id| MailListEntry {
            email: EmailRow {
                id,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut newest_first = vec![row(2), row(1)];
        add_server_only_note(&mut newest_first, 4, ListOrder::NewestFirst);
        assert_eq!(newest_first[2].group_kind, "server-only");
        assert_eq!(newest_first[2].group_count, 4);

        let mut oldest_first = vec![row(1), row(2)];
        add_server_only_note(&mut oldest_first, 4, ListOrder::OldestFirst);
        assert_eq!(oldest_first[0].group_kind, "server-only");
        assert_eq!(oldest_first[1].email.id, 1);

        let mut none = vec![row(1)];
        add_server_only_note(&mut none, 0, ListOrder::OldestFirst);
        assert_eq!(none.len(), 1);
    }

    #[test]
    fn a_list_opened_further_down_starts_with_its_earlier_mail() {
        let row = |id| MailListEntry {
            email: EmailRow {
                id,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut window = vec![row(300)];
        let start = MailCursor::Thread(flectar_mail_core::models::ThreadCursor {
            last_message_at: 300,
            thread_id: 299,
        });
        add_earlier_row(&mut window, Some(start));
        assert_eq!(window[0].group_kind, "earlier");
        assert_eq!(window[1].email.id, 300);
        let mut whole = vec![row(1)];
        add_earlier_row(&mut whole, None);
        assert_eq!(whole.len(), 1);
    }

    #[test]
    fn message_times_show_the_clock_for_recent_mail_and_dates_for_older_mail() {
        let at_noon = |year, month, day| {
            let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
                .unwrap()
                .and_hms_opt(12, 0, 0)
                .unwrap();
            Local.from_local_datetime(&naive).single().unwrap()
        };
        let now = at_noon(2026, 1, 5);
        let today = now.timestamp_millis();
        let yesterday = at_noon(2026, 1, 4).timestamp_millis();
        let this_year = at_noon(2026, 1, 2).timestamp_millis();
        let last_year = at_noon(2025, 12, 20).timestamp_millis();

        assert_eq!(mail_list_time(today, &now), "12:00");
        assert_eq!(mail_list_time(yesterday, &now), "12:00");
        assert_eq!(mail_list_time(this_year, &now), "Jan 2");
        assert_eq!(mail_list_time(last_year, &now), "Dec 20, 2025");
        assert_eq!(mail_list_time(0, &now), "");
        assert_eq!(message_time(today, &now), "12:00");
        assert_eq!(message_time(yesterday, &now), "Yesterday");
        assert_eq!(message_time(last_year, &now), "Dec 20, 2025");
    }

    #[test]
    fn a_column_of_dates_knows_the_longest_it_can_show() {
        let received = longest_list_times(false);
        for text in ["Jan 00, 0000", "Sep 88, 8888", "Dec 44", "00:00"] {
            assert!(received.lines().any(|line| line == text), "{text}");
        }
        let now = Local.with_ymd_and_hms(2026, 12, 20, 12, 0, 0).unwrap();
        let next_year = Local.with_ymd_and_hms(2027, 11, 13, 8, 0, 0).unwrap();
        let shown = upcoming_time(next_year.timestamp_millis(), &now);
        let shown = shown.replace(|c: char| c.is_ascii_digit(), "8");
        let ahead = longest_list_times(true);
        assert!(ahead.lines().any(|line| line == shown), "{shown}");
        assert!(!received.contains(&shown), "{shown}");
    }

    #[test]
    fn times_ahead_name_the_year_once_it_is_another() {
        let at = |year, month, day, hour| {
            let naive = chrono::NaiveDate::from_ymd_opt(year, month, day)
                .unwrap()
                .and_hms_opt(hour, 0, 0)
                .unwrap();
            Local.from_local_datetime(&naive).single().unwrap()
        };
        let now = at(2026, 12, 20, 12);
        let ahead = |year, month, day, hour| {
            upcoming_time(at(year, month, day, hour).timestamp_millis(), &now)
        };
        assert_eq!(ahead(2026, 12, 20, 18), "18:00");
        assert!(ahead(2026, 12, 30, 8).starts_with("Dec 30"));
        assert!(!ahead(2026, 12, 30, 8).contains("2026"));
        let next_year = ahead(2027, 1, 13, 8);
        assert!(next_year.contains("2027"), "{next_year}");
    }

    #[test]
    fn unchanged_mail_rows_do_not_emit_updates() {
        use slint::private_unstable_api::re_exports::{
            ModelChangeListener, ModelChangeListenerContainer,
        };
        use std::pin::Pin;
        #[derive(Default)]
        struct Listener(Rc<RefCell<Vec<usize>>>);
        impl ModelChangeListener for Listener {
            fn row_changed(self: Pin<&Self>, row: usize) {
                self.0.borrow_mut().push(row);
            }
            fn row_added(self: Pin<&Self>, _: usize, _: usize) {
                panic!("unexpected insertion");
            }
            fn row_removed(self: Pin<&Self>, _: usize, _: usize) {
                panic!("unexpected removal");
            }
            fn reset(self: Pin<&Self>) {
                panic!("unexpected reset");
            }
        }
        let messages = vec![message(1), message(2), message(3)];
        let presentation = AccountPresentationSettings::default();
        let project = |selected| {
            make_rows(
                &messages,
                Some(selected),
                &HashSet::new(),
                &HashMap::new(),
                &[],
                &presentation,
            )
        };
        let model = VecModel::from(project(1));
        let changes = Rc::new(RefCell::new(Vec::new()));
        let listener = Box::pin(ModelChangeListenerContainer::new(Listener(changes.clone())));
        model
            .model_tracker()
            .attach_peer(listener.as_ref().model_peer());
        reconcile_model_rows_by(&model, project(1), |row| row.id, same_email_row);
        assert!(changes.borrow().is_empty());
        reconcile_model_rows_by(&model, project(2), |row| row.id, same_email_row);
        assert_eq!(*changes.borrow(), vec![0, 1]);
        let mut updated = project(2);
        updated[2].unread = !updated[2].unread;
        assert!(!same_email_row(&model.row_data(2).unwrap(), &updated[2]));
    }

    #[test]
    fn unchanged_images_keep_their_identity() {
        let icon = FaviconImage {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255].into(),
        };
        let image = slint_image(&icon);
        assert_eq!(image, slint_image(&icon.clone()));
    }

    #[test]
    fn browsing_keeps_only_the_selected_body_in_memory() {
        let mut rows: Vec<_> = (0..100).map(message).collect();
        for id in 0..100 {
            rows[id].html = Some("<p>Large cached body</p>".repeat(10_000));
            rows[id].text = Some("Large cached body".repeat(10_000));
            rows[id].body_pending = false;
            release_unselected_bodies(&mut rows, Some(id as i32));
            assert_eq!(rows.iter().filter(|r| r.html.is_some()).count(), 1);
            assert_eq!(rows.iter().filter(|r| r.text.is_some()).count(), 1);
            assert!(rows.iter().all(|r| r.id == id as i32 || r.body_pending));
        }
        release_unselected_bodies(&mut rows, None);
        assert!(rows.iter().all(|r| r.html.is_none() && r.text.is_none()));
    }

    #[test]
    fn a_change_behind_another_view_is_read_once_mail_shows() {
        let unseen = ChangedUnseen::default();
        // With mail shown a change is read at once, and nothing waits.
        assert!(unseen.read_again(Some(7), true, true));
        assert!(!unseen.read_again(Some(7), false, true));
        // Behind another view it waits, and is read once when mail shows.
        assert!(!unseen.read_again(Some(7), true, false));
        assert!(!unseen.read_again(Some(7), false, false));
        assert!(unseen.read_again(Some(7), false, true));
        assert!(!unseen.read_again(Some(7), false, true));
        // A conversation opened since then was read as it opened.
        assert!(!unseen.read_again(Some(7), true, false));
        assert!(!unseen.read_again(Some(9), false, true));
        assert!(!unseen.read_again(Some(7), false, true));
        // Mail that changed with no conversation open leaves nothing to read.
        assert!(!unseen.read_again(None, true, false));
        assert!(!unseen.read_again(None, false, true));
        assert!(!unseen.read_again(Some(7), false, true));
        // A read that hiding mail stopped is asked again when mail shows.
        unseen.read_stopped(Some(7));
        assert!(!unseen.read_again(Some(7), false, false));
        assert!(unseen.read_again(Some(7), false, true));
        assert!(!unseen.read_again(Some(7), false, true));
        unseen.read_stopped(None);
        assert!(!unseen.read_again(None, false, true));
    }

    #[test]
    fn conversation_rows_keep_messages_separate_and_select_one() {
        let mut received = message(10);
        received.sender = "Maya".into();
        received.preview = "Could we move the review to Tuesday?".into();
        received.unread = true;
        let mut sent = message(11);
        sent.sender = "Alex".into();
        sent.preview = "Tuesday works for me.".into();
        sent.is_outgoing = true;

        let rows = make_thread_rows(&[received, sent], 1, &HashMap::new(), &[]);

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].sender, "Maya");
        assert!(rows[0].unread);
        assert!(!rows[0].selected);
        assert!(rows[1].outgoing);
        assert!(rows[1].selected);
    }

    #[test]
    fn a_card_says_draft_until_something_sends_it() {
        let draft = |id| {
            let mut draft = message(id);
            draft.label = "DRAFT".into();
            draft.is_outgoing = true;
            draft
        };
        let mut sent = message(1);
        sent.label = "SENT".into();
        let mut scheduled = draft(3);
        scheduled.send_at = Some(1);
        let mut leaving = draft(4);
        leaving.being_sent = true;
        let messages = [sent, draft(2), scheduled, leaving];
        let rows = make_thread_rows(&messages, 0, &HashMap::new(), &[]);
        let drafts = rows.iter().map(|row| row.draft).collect::<Vec<_>>();
        assert_eq!(drafts, [false, true, false, false]);
    }

    #[test]
    fn account_scopes_match_by_id_whatever_the_display_name() {
        let mut row = message(1);
        row.starred = true;
        let scope = |account_id, mailbox| Scope::Account {
            account_id,
            mailbox,
        };
        for account in ["Work / Personal", "Unified Work", "Folder:Work"] {
            row.account = account.into();
            for mailbox in StandardMailbox::ALL {
                row.folder = mailbox.label().into();
                assert!(scope_matches(&row, scope(1, mailbox)));
                assert!(scope_matches(&row, Scope::Unified(mailbox)));
                assert!(!scope_matches(&row, scope(2, mailbox)));
                assert!(scope_matches(&row, scope(1, StandardMailbox::Starred)));
            }
        }
        row.starred = false;
        row.folder = "Inbox".into();
        assert!(!scope_matches(&row, scope(1, StandardMailbox::Starred)));
        assert!(!scope_matches(&row, scope(1, StandardMailbox::Sent)));
    }

    pub(super) fn message(id: i32) -> MailMessage {
        MailMessage {
            id,
            thread_id: Some(i64::from(id)),
            message_id: None,
            account_id: 1,
            account: String::new(),
            folder: String::new(),
            sender: String::new(),
            to_others: false,
            address: String::new(),
            domain: String::new(),
            initials: String::new(),
            subject: String::new(),
            preview: String::new(),
            date_ms: 0,
            snoozed_until: None,
            send_at: None,
            send_error: None,
            send_uncertain: false,
            send_waiting: false,
            being_sent: false,
            reply_reminder_at: None,
            reply_reminder_due: false,
            to: String::new(),
            to_people: Vec::new(),
            cc_people: Vec::new(),
            reply_to_people: Vec::new(),
            reply_to_line: None,
            repeated_end: Default::default(),
            label: String::new(),
            unread: false,
            starred: false,
            has_attachments: false,
            message_count: 1,
            has_replied: false,
            high_importance: false,
            is_outgoing: false,
            labels: Vec::new(),
            html: None,
            html_part: false,
            text: None,
            attachments: Vec::new(),
            body_pending: true,
            body_failure: String::new(),
            sender_verification: String::new(),
            remote_image_sender: None,
            can_unsubscribe: false,
            can_block: false,
            reply_list: None,
            in_drafts: false,
            in_scheduled: false,
            in_shared_mailbox: false,
            sender_blocked: false,
            in_spam: false,
            unwanted: false,
            text_repair: Default::default(),
            invitation: None,
            receipt: None,
            returned_receipts: Vec::new(),
            refused_recipients: Vec::new(),
            verification_code: None,
            account_uses_labels: false,
            first_attachment: None,
            attachment_total: 0,
            details: None,
            detached: false,
            rights: Default::default(),
            in_trash: Default::default(),
            from_trash: false,
            archivable: Default::default(),
            archive_list: Default::default(),
        }
    }

    /// A search can list mail in Spam next to other mail.
    #[test]
    fn icons_are_fetched_for_neither_spam_nor_blocked_senders() {
        let domains = ["a.example", "b.example", "c.example", "d.example"];
        let mut mail = [message(1), message(2), message(3), message(4)];
        for (message, domain) in mail.iter_mut().zip(domains) {
            message.domain = domain.into();
        }
        assert_eq!(icon_domains(&mail), domains);
        mail[0].unwanted = true;
        mail[1].in_spam = true;
        mail[2].sender_blocked = true;
        assert_eq!(icon_domains(&mail), ["d.example"]);
    }

    #[test]
    fn the_details_list_every_address_and_when_it_was_sent() {
        use flectar_mail_core::models::Address;
        let mut email = message(1);
        email.sender = "Ada Lovelace".into();
        email.address = "ada@example.com".into();
        email.to_people = vec![
            Address {
                name: Some("Grace".into()),
                email: "grace@example.com".into(),
            },
            Address {
                name: None,
                email: "alan@example.com".into(),
            },
        ];
        // A name that only repeats the address is left out.
        email.cc_people = vec![Address {
            name: Some("Edsger@Example.com".into()),
            email: "edsger@example.com".into(),
        }];
        email.date_ms = 1_763_745_720_000;
        let details = super::super::mail_render_projection::message_details(&email, false, &[]);
        let rows = |model: ModelRc<MessagePerson>| {
            (0..model.row_count())
                .filter_map(|index| model.row_data(index))
                .map(|row| row.text.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(details.from.text, "Ada Lovelace <ada@example.com>");
        assert_eq!(
            rows(details.to),
            ["Grace <grace@example.com>", "alan@example.com"]
        );
        assert_eq!(rows(details.cc), ["edsger@example.com"]);
        assert!(details.date.contains("2025"), "{}", details.date);
    }

    #[test]
    fn the_details_offer_to_save_everyone_but_oneself_and_a_drafts_people() {
        use flectar_mail_core::models::Address;
        let mut email = message(1);
        email.sender = "Ada Lovelace".into();
        email.address = "ada@lovelace.example".into();
        email.to_people = vec![Address {
            name: Some("Me".into()),
            email: "me@home.example".into(),
        }];
        email.cc_people = vec![
            Address {
                name: Some(" Grace Hopper ".into()),
                email: "grace@hopper.example".into(),
            },
            Address {
                name: None,
                email: "alan@turing.example".into(),
            },
            Address {
                name: Some("No one".into()),
                email: "undisclosed-recipients:".into(),
            },
        ];
        let own = ["Me@Home.example".to_owned()];
        let people = |model: ModelRc<MessagePerson>| {
            (0..model.row_count())
                .filter_map(|index| model.row_data(index))
                .map(|person| {
                    (
                        person.name.to_string(),
                        person.address.to_string(),
                        person.offered,
                    )
                })
                .collect::<Vec<_>>()
        };
        let details = super::super::mail_render_projection::message_details(&email, false, &own);
        assert_eq!(
            (
                details.from.name.as_str(),
                details.from.address.as_str(),
                details.from.offered
            ),
            ("Ada Lovelace", "ada@lovelace.example", true)
        );
        // The user's own address isn't someone to save.
        assert_eq!(
            people(details.to),
            [("Me".into(), "me@home.example".into(), false)]
        );
        // Nor is an address a contact can't keep. Someone with no name is
        // known by their address alone.
        assert_eq!(
            people(details.cc),
            [
                ("Grace Hopper".into(), "grace@hopper.example".into(), true),
                (String::new(), "alan@turing.example".into(), true),
                ("No one".into(), "undisclosed-recipients:".into(), false),
            ]
        );
        assert!(!details.from.saved);

        // Mail the user sent is from them.
        email.is_outgoing = true;
        let details = super::super::mail_render_projection::message_details(&email, false, &own);
        assert!(!details.from.offered);
        assert!(
            people(details.cc)
                .iter()
                .all(|(name, _, offered)| *offered || name == "No one")
        );

        // A draft offers no one.
        let details = super::super::mail_render_projection::message_details(&email, true, &own);
        assert!(!details.from.offered);
        assert!(people(details.cc).iter().all(|(_, _, offered)| !offered));
    }

    #[test]
    fn the_details_say_where_replies_go_and_whether_to_warn() {
        use flectar_mail_core::models::Address;
        use flectar_mail_core::reply_to_line::ReplyToLine;
        let mut email = message(1);
        let details = super::super::mail_render_projection::message_details(&email, false, &[]);
        assert_eq!(details.reply_to.row_count(), 0);
        assert_eq!(details.reply_to_addresses, "");
        assert!(!details.reply_to_warning);

        let people = vec![
            Address {
                name: Some("Billing".into()),
                email: "collect@elsewhere.test".into(),
            },
            Address {
                name: None,
                email: " desk@elsewhere.test ".into(),
            },
        ];
        // A list that asks replies to go to itself hides the line, and its
        // details still say so.
        email.reply_to_people = people.clone();
        let details = super::super::mail_render_projection::message_details(&email, false, &[]);
        assert_eq!(details.reply_to_addresses, "");
        assert_eq!(details.reply_to.row_count(), 2);

        email.reply_to_line = Some(ReplyToLine {
            addresses: people,
            warning: true,
        });
        let details = super::super::mail_render_projection::message_details(&email, false, &[]);
        assert_eq!(
            details.reply_to.row_data(0).unwrap(),
            "Billing <collect@elsewhere.test>"
        );
        assert_eq!(details.reply_to.row_data(1).unwrap(), "desk@elsewhere.test");
        assert_eq!(
            details.reply_to_addresses,
            "collect@elsewhere.test, desk@elsewhere.test"
        );
        assert!(details.reply_to_warning);
    }

    #[test]
    fn the_details_show_lookalike_domains_in_ascii() {
        use flectar_mail_core::models::Address;
        use flectar_mail_core::reply_to_line::ReplyToLine;
        let mut email = message(1);
        email.sender = "Support".into();
        email.address = "help@аррӏе.com".into();
        let reply = Address {
            name: Some("Billing".into()),
            email: "pay@xn--pypal-4ve.com".into(),
        };
        email.reply_to_people = vec![reply.clone()];
        email.reply_to_line = Some(ReplyToLine {
            addresses: vec![reply],
            warning: false,
        });
        let details = super::super::mail_render_projection::message_details(&email, false, &[]);
        assert_eq!(details.from.text, "Support <help@xn--80ak6aa92e.com>");
        assert_eq!(details.reply_to.row_data(0).unwrap(), "Billing <pay@xn--pypal-4ve.com>");
        assert_eq!(details.reply_to_addresses, "pay@xn--pypal-4ve.com");
    }

    #[test]
    fn thread_rows_show_lookalike_domains_in_ascii() {
        let mut msg = message(1);
        msg.sender = "help@аррӏе.com".into();
        msg.address = "help@аррӏе.com".into();
        let rows = make_thread_rows(&[msg], 0, &HashMap::new(), &[]);
        assert_eq!(rows[0].sender, "help@xn--80ak6aa92e.com");
        assert_eq!(rows[0].address, "help@xn--80ak6aa92e.com");
    }

    #[test]
    fn a_refreshed_row_keeps_the_open_messages_reply_to() {
        use flectar_mail_core::models::Address;
        use flectar_mail_core::reply_to_line::ReplyToLine;
        let line = ReplyToLine {
            addresses: vec![Address {
                name: None,
                email: "desk@example.com".into(),
            }],
            warning: false,
        };
        let mut open = message(1);
        open.body_pending = false;
        open.reply_to_line = Some(line.clone());
        open.reply_to_people = line.addresses.clone();
        open.reply_list = Some("users@lists.example".into());
        let mut old = vec![open];
        let mut refreshed = vec![message(1)];
        carry_selected_detail(&mut old, &mut refreshed, Some(1));
        assert_eq!(refreshed[0].reply_to_people, line.addresses);
        assert_eq!(refreshed[0].reply_to_line, Some(line));
        assert_eq!(
            refreshed[0].reply_list.as_deref(),
            Some("users@lists.example")
        );
    }

    #[test]
    fn mail_rows_use_the_assigned_profile_color_and_name() {
        let mut email = message(1);
        email.account = "Client".into();
        let presentation = AccountPresentationSettings {
            profiles: vec![MailProfile {
                id: "work".into(),
                name: "Work".into(),
                color: "#EA580C".into(),
                account_ids: vec![1],
            }],
            active_profile: None,
            show_markers: true,
            account_colors: HashMap::new(),
        };

        let rows = make_rows(
            &[email],
            None,
            &HashSet::new(),
            &HashMap::new(),
            &[],
            &presentation,
        );

        assert_eq!(rows[0].account, "Client");
        assert_eq!(rows[0].account_profile, "Work");
        assert_eq!(
            rows[0].account_color,
            slint::Color::from_rgb_u8(0xea, 0x58, 0x0c)
        );
        assert!(rows[0].show_account_marker);
    }

    #[test]
    fn head_refresh_merges_into_the_retained_tail() {
        let mut current = (1..=50).map(message).collect::<Vec<_>>();
        current[49].html = Some("retained body".repeat(1_000));
        let retained_body_ptr = current[49].html.as_ref().unwrap().as_ptr();
        let refreshed = [101, 102]
            .into_iter()
            .chain(1..=23)
            .map(message)
            .collect::<Vec<_>>();
        let (merged, retained_tail, _) = merge_refreshed_mail_head(
            current,
            refreshed,
            Some(MailCursor::Thread(ThreadCursor {
                last_message_at: 0,
                thread_id: 23,
            })),
            &[],
        );

        assert!(retained_tail);
        assert_eq!(merged.len(), 52);
        assert_eq!(
            merged
                .iter()
                .map(|row| row.id)
                .collect::<HashSet<_>>()
                .len(),
            52
        );
        assert_eq!(merged[0].id, 101);
        assert_eq!(merged[24].id, 23);
        assert_eq!(merged[25].id, 24);
        assert_eq!(merged.last().map(|row| row.id), Some(50));
        assert_eq!(
            merged.last().unwrap().html.as_ref().unwrap().as_ptr(),
            retained_body_ptr,
            "retained tail should move its body buffer without a deep copy"
        );
    }

    #[test]
    fn filtered_rows_borrow_loaded_message_bodies() {
        let mut messages = vec![message(1), message(2)];
        messages[0].folder = "Inbox".into();
        messages[1].folder = "Archive".into();
        messages[0].html = Some("large selected body".repeat(1_000));
        let filtered = filtered_messages(&messages, Scope::UNIFIED_INBOX, "", "All mail", None);
        assert_eq!(filtered.len(), 1);
        assert!(std::ptr::eq(filtered[0], &messages[0]));
        assert_eq!(filtered[0].html.as_ref().unwrap().as_ptr(), messages[0].html.as_ref().unwrap().as_ptr());
    }

    #[test]
    fn selected_detail_moves_into_refreshed_head() {
        let mut old = vec![message(1), message(2)];
        old[0].body_pending = false;
        old[0].html = Some("selected HTML".repeat(1_000));
        old[0].text = Some("selected text".repeat(1_000));
        old[0].to = "recipient@example.org".into();
        old[0].attachments = vec![flectar_mail_core::models::AttachmentMeta {
            id: 7,
            filename: Some("selected.txt".into()),
            mime_type: Some("text/plain".into()),
            size: Some(42),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        }];
        let html_ptr = old[0].html.as_ref().unwrap().as_ptr();
        let text_ptr = old[0].text.as_ref().unwrap().as_ptr();
        let to_ptr = old[0].to.as_ptr();
        let attachments_ptr = old[0].attachments.as_ptr();
        let mut fresh = vec![message(1), message(2)];

        carry_selected_detail(&mut old, &mut fresh, Some(1));

        assert_eq!(fresh[0].html.as_ref().unwrap().as_ptr(), html_ptr);
        assert_eq!(fresh[0].text.as_ref().unwrap().as_ptr(), text_ptr);
        assert_eq!(fresh[0].to, "recipient@example.org");
        assert_eq!(fresh[0].to.as_ptr(), to_ptr);
        assert_eq!(fresh[0].attachments.as_ptr(), attachments_ptr);
        assert_eq!(fresh[0].attachments[0].id, 7);
        assert!(!fresh[0].body_pending);
        assert!(old[0].html.is_none() && old[0].text.is_none());
        assert!(fresh[1].html.is_none());
    }

    #[test]
    fn selected_detail_handoff_skips_pending_or_removed_rows() {
        let mut old = vec![message(1), message(2)];
        old[0].html = Some("outdated pending body".into());
        old[0].body_pending = true;
        let mut fresh = vec![message(1)];

        carry_selected_detail(&mut old, &mut fresh, Some(1));
        assert!(fresh[0].html.is_none());
        assert!(fresh[0].body_pending);
        assert!(old[0].html.is_some());

        old[1].body_pending = false;
        old[1].html = Some("removed selected body".into());
        carry_selected_detail(&mut old, &mut fresh, Some(2));
        assert!(fresh[0].html.is_none());
        assert!(old[1].html.is_some());
    }

    #[test]
    fn refresh_without_a_shared_row_drops_the_old_rows() {
        let current = (1..=50).map(message).collect::<Vec<_>>();
        let refreshed = (101..=150).map(message).collect::<Vec<_>>();
        let (merged, retained_tail, _) = merge_refreshed_mail_head(
            current,
            refreshed,
            Some(MailCursor::Thread(ThreadCursor {
                last_message_at: 0,
                thread_id: 150,
            })),
            &[],
        );
        assert!(!retained_tail);
        assert_eq!(
            merged.iter().map(|row| row.id).collect::<Vec<_>>(),
            (101..=150).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_row_removed_from_the_end_does_not_return_below_older_mail() {
        // Row 50 left the mailbox, so the refresh of 50 rows reaches row 51.
        let current = (1..=50).map(message).collect::<Vec<_>>();
        let refreshed = (1..=49).chain([51]).map(message).collect::<Vec<_>>();
        let (merged, retained_tail, _) = merge_refreshed_mail_head(
            current,
            refreshed,
            Some(MailCursor::Thread(ThreadCursor {
                last_message_at: 0,
                thread_id: 51,
            })),
            &[],
        );
        assert!(!retained_tail);
        assert_eq!(
            merged.iter().map(|row| row.id).collect::<Vec<_>>(),
            (1..=49).chain([51]).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_short_list_keeps_the_rows_new_mail_pushes_down() {
        let current = (1..=PAGE_SIZE as i32).map(message).collect::<Vec<_>>();
        let refreshed = (101..=106)
            .chain(1..=PAGE_SIZE as i32 - 6)
            .map(message)
            .collect::<Vec<_>>();
        let (merged, retained_tail, _) = merge_refreshed_mail_head(
            current,
            refreshed,
            Some(MailCursor::Thread(ThreadCursor {
                last_message_at: 0,
                thread_id: PAGE_SIZE as i64 - 6,
            })),
            &[],
        );
        assert!(retained_tail);
        assert_eq!(
            merged.iter().map(|row| row.id).collect::<Vec<_>>(),
            (101..=106).chain(1..=PAGE_SIZE as i32).collect::<Vec<_>>()
        );
    }

    #[test]
    fn exhausted_head_refresh_replaces_the_old_tail() {
        let current = (1..=50).map(message).collect::<Vec<_>>();
        let refreshed = (1..=12).map(message).collect::<Vec<_>>();
        let (merged, retained_tail, _) = merge_refreshed_mail_head(current, refreshed, None, &[]);
        assert!(!retained_tail);
        assert_eq!(merged.len(), 12);
    }

    #[test]
    fn acted_on_message_beyond_the_first_page_is_dropped_from_the_retained_tail() {
        // 50 messages loaded; the acted-on message (id 40) sits in the
        // retained tail, well beyond the refreshed head.
        let current = (1..=50).map(message).collect::<Vec<_>>();
        let refreshed = (1..=23).map(message).collect::<Vec<_>>();
        let (merged, retained_tail, _) = merge_refreshed_mail_head(
            current,
            refreshed,
            Some(MailCursor::Thread(ThreadCursor {
                last_message_at: 0,
                thread_id: 23,
            })),
            &[40],
        );

        assert!(retained_tail);
        assert!(
            merged.iter().all(|row| row.id != 40),
            "the archived/spammed/trashed message must not survive in the retained tail"
        );
        assert_eq!(merged.len(), 49);
    }

    #[test]
    fn acted_on_message_still_present_in_the_refreshed_head_is_kept() {
        // The acted-on message is in the freshly refreshed head, not the
        // retained tail (e.g. it's still visible in the current scope) — it
        // must not be dropped just because `drop_id` names it.
        let current = (1..=50).map(message).collect::<Vec<_>>();
        let refreshed = (1..=23).map(message).collect::<Vec<_>>();
        let (merged, _, _) = merge_refreshed_mail_head(
            current,
            refreshed,
            Some(MailCursor::Thread(ThreadCursor {
                last_message_at: 0,
                thread_id: 23,
            })),
            &[10],
        );

        assert!(merged.iter().any(|row| row.id == 10));
    }

    #[test]
    fn adjacent_message_ids_follow_visible_list_order() {
        let messages = [10, 20, 30].into_iter().map(message).collect::<Vec<_>>();

        assert_eq!(adjacent_message_ids(&messages, Some(10)), (-1, 20));
        assert_eq!(adjacent_message_ids(&messages, Some(20)), (10, 30));
        assert_eq!(adjacent_message_ids(&messages, Some(30)), (20, -1));
        assert_eq!(adjacent_message_ids(&messages, None), (-1, -1));
        assert_eq!(adjacent_message_ids(&messages, Some(99)), (-1, -1));
    }

    #[test]
    fn removed_selection_advances_to_the_next_surviving_row() {
        let order = [10, 20, 30, 40];
        let visible = |ids: &[i32]| ids.iter().map(|id| (*id, false)).collect::<HashMap<_, _>>();
        let next =
            |removed, left: &[i32]| successor_selection("next", &order, removed, &visible(left));

        assert_eq!(next(20, &[10, 30, 40]), Some(30));
        // Rows removed in the same batch are skipped.
        assert_eq!(next(20, &[10, 40]), Some(40));
        // The last row falls back to the nearest row above it.
        assert_eq!(next(40, &[10, 20]), Some(20));
        assert_eq!(next(20, &[]), None);
        assert_eq!(next(99, &[10]), None);
    }

    #[test]
    fn what_follows_a_removed_selection_is_as_chosen() {
        let order = [10, 20, 30, 40, 50];
        let after = |choice, removed, unread: &[i32]| {
            let visible = order
                .iter()
                .filter(|id| **id != removed)
                .map(|id| (*id, unread.contains(id)))
                .collect::<HashMap<_, _>>();
            successor_selection(choice, &order, removed, &visible)
        };

        assert_eq!(after("previous", 30, &[]), Some(20));
        // The first row falls back to the one below it.
        assert_eq!(after("previous", 10, &[]), Some(20));
        assert_eq!(after("list", 30, &[20, 40]), None);

        // The nearest unread row, on either side, and below when both are as
        // far.
        assert_eq!(after("nextUnread", 30, &[10, 40]), Some(40));
        assert_eq!(after("nextUnread", 30, &[20, 50]), Some(20));
        assert_eq!(after("nextUnread", 30, &[20, 40]), Some(40));
        assert_eq!(after("nextUnread", 50, &[10]), Some(10));
        // Without one it goes on as usual.
        assert_eq!(after("nextUnread", 30, &[]), Some(40));
        assert_eq!(after("nextUnread", 50, &[]), Some(40));
    }

    fn project_row(email: &MailMessage) -> EmailRow {
        make_rows(
            std::slice::from_ref(email),
            None,
            &HashSet::new(),
            &HashMap::new(),
            &[],
            &AccountPresentationSettings::default(),
        )
        .remove(0)
    }

    /// Whether a row that `mark` marks is another one than before.
    fn marking_shows(mark: impl Fn(&mut EmailRow)) -> bool {
        let row = project_row(&message(1));
        let mut marked = row.clone();
        mark(&mut marked);
        assert!(same_email_row(&row, &row.clone()));
        !same_email_row(&row, &marked)
    }

    #[test]
    fn a_row_changes_once_its_conversation_is_ignored() {
        assert!(marking_shows(|row| row.ignored = true));
    }

    #[test]
    fn a_row_changes_once_a_reply_is_due() {
        assert!(marking_shows(|row| row.reply_due = true));
    }

    #[test]
    fn a_row_changes_with_its_importance() {
        assert!(marking_shows(|row| row.high_importance = true));
    }

    #[test]
    fn mail_rows_know_how_their_account_files_labels() {
        let mut email = message(1);
        email.account_uses_labels = true;
        let row = project_row(&email);
        assert!(row.account_uses_labels);
        email.account_uses_labels = false;
        assert!(!same_email_row(&row, &project_row(&email)));
    }

    #[test]
    fn mail_rows_offer_verification_codes() {
        let mut email = message(1);
        email.verification_code = Some("482913".into());
        let row = project_row(&email);
        assert_eq!(row.verification_code, "482913");
        assert_eq!(row.verification_code_spelled, "4 8 2 9 1 3");

        // A newer code refreshes the row in place.
        email.verification_code = Some("551203".into());
        assert!(!same_email_row(&row, &project_row(&email)));
        email.verification_code = None;
        let cleared = project_row(&email);
        assert_eq!(cleared.verification_code, "");
        assert_eq!(cleared.verification_code_spelled, "");
    }

    #[test]
    fn mail_rows_offer_the_first_file() {
        let mut email = message(1);
        email.first_attachment = Some(flectar_mail_core::models::AttachmentMeta {
            id: 9,
            filename: Some("Joel-Solano-CV.pdf".into()),
            mime_type: Some("application/pdf".into()),
            size: Some(2048),
            is_inline: false,
            in_body: false,
            holds_files: false,
            inside_message: false,
        });
        email.attachment_total = 3;
        let row = project_row(&email);
        assert_eq!(row.attachment.id, "9");
        assert_eq!(row.attachment.stem, "Joel-Solano-CV");
        assert_eq!(row.attachment.extension, ".pdf");
        assert_eq!(row.attachment.kind, "pdf");
        assert!(row.attachment.previewable);
        assert_eq!(row.attachment_total, 3);

        // Another file refreshes the row in place.
        email.attachment_total = 4;
        assert!(!same_email_row(&row, &project_row(&email)));
    }

    #[test]
    fn label_summary_uses_label_order_and_ignores_unknown_ids() {
        let labels = vec![
            flectar_mail_core::models::Label {
                id: 2,
                name: "Work".into(),
                color: "#2563eb".into(),
                keyword: "Work".into(),
                position: 0,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
            flectar_mail_core::models::Label {
                id: 4,
                name: "Follow up".into(),
                color: "#7c3aed".into(),
                keyword: "Follow_up".into(),
                position: 1,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
        ];

        assert_eq!(label_summary(&[4, 99, 2], &labels), "Work · Follow up");
    }

    #[test]
    fn label_search_is_case_insensitive_and_keeps_membership() {
        let mut selected = message(12);
        selected.labels = vec![4];
        let labels = vec![
            flectar_mail_core::models::Label {
                id: 2,
                name: "Work".into(),
                color: "#2563eb".into(),
                keyword: "Work".into(),
                position: 0,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
            flectar_mail_core::models::Label {
                id: 4,
                name: "Follow Up".into(),
                color: "#7c3aed".into(),
                keyword: "Follow_Up".into(),
                position: 1,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
        ];

        let results = make_label_rows(&labels, Some(&selected), "FOLLOW");
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Follow Up");
        assert!(results[0].applied);
    }

    #[test]
    fn label_picker_only_offers_the_selected_account_and_global_labels() {
        let mut selected = message(12);
        selected.account_id = 7;
        selected.account = "Work".into();
        let label = |id, owner_account_id| flectar_mail_core::models::Label {
            id,
            name: format!("Label {id}"),
            color: "#2563eb".into(),
            keyword: format!("Label{id}"),
            position: id,
            owner_account_id,
            is_auto: false,
            list_visibility: Default::default(),
        };
        let labels = vec![label(1, Some(7)), label(2, Some(8)), label(3, None)];

        let results = make_label_rows(&labels, Some(&selected), "");

        assert_eq!(
            results.iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(results[0].account_name, "Work");
        assert_eq!(results[1].account_name, "All accounts");
        assert!(results[1].is_global);

        // Mail whose server keeps its labels as they are gets this device's.
        selected.rights.set_keywords = false;
        let results = make_label_rows(&labels, Some(&selected), "");
        assert_eq!(results.iter().map(|row| row.id).collect::<Vec<_>>(), [3]);
    }

    /// The number beside a label is that of the key that puts it on the
    /// message, also while the menu is searched.
    #[test]
    fn labels_in_the_menu_have_the_number_of_their_key() {
        let label = |id: i64, is_auto| flectar_mail_core::models::Label {
            id,
            name: format!("Label {id}"),
            color: "#2563eb".into(),
            keyword: format!("Label{id}"),
            position: id,
            owner_account_id: None,
            is_auto,
            list_visibility: Default::default(),
        };
        let mut labels = vec![label(20, true)];
        labels.extend((1..=11).map(|id| label(id, false)));
        let selected = message(12);
        let places = |selected, search| {
            make_label_rows(&labels, selected, search)
                .iter()
                .map(|row| (row.id, row.place))
                .collect::<Vec<_>>()
        };
        let mut expected = vec![(20, 0)];
        expected.extend((1..=9).map(|id| (id, id)));
        expected.extend([(10, 0), (11, 0)]);
        assert_eq!(places(Some(&selected), ""), expected);
        assert_eq!(places(Some(&selected), "label 3"), [(3, 3)]);
        // The sidebar's labels are of every account.
        assert_eq!(places(None, "label 3"), [(3, 0)]);
    }

    #[test]
    fn mail_rows_only_keep_applied_colored_labels_for_list_chips() {
        let mut email = message(12);
        email.labels = vec![4];
        let labels = vec![
            flectar_mail_core::models::Label {
                id: 2,
                name: "Personal".into(),
                color: "#ef4444".into(),
                keyword: "Personal".into(),
                position: 0,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
            flectar_mail_core::models::Label {
                id: 4,
                name: "Viaje".into(),
                color: "#7c3aed".into(),
                keyword: "Viaje".into(),
                position: 1,
                owner_account_id: None,
                is_auto: false,
                list_visibility: Default::default(),
            },
        ];

        let rows = make_rows(
            &[email],
            None,
            &HashSet::new(),
            &HashMap::new(),
            &labels,
            &AccountPresentationSettings::default(),
        );
        assert_eq!(rows[0].labels.row_count(), 1);
        let label = rows[0].labels.row_data(0).expect("projected label");
        assert_eq!(label.name, "Viaje");
        assert_eq!(label.color, slint::Color::from_rgb_u8(0x7c, 0x3a, 0xed));
    }

    #[test]
    fn matching_sidebar_folder_uses_the_label_color() {
        let mailboxes = vec![MailboxEntry {
            account_id: 1,
            folder_id: 7,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: false,
            is_selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            can_hide: false,
            label: "Projects".into(),
            scope: Some(Scope::Folder(7)),
            context: "Account".into(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 0,
            mail_rights: Default::default(),
        }];
        let labels = vec![flectar_mail_core::models::Label {
            id: 7,
            name: "Projects".into(),
            color: "#22c55e".into(),
            keyword: "Projects".into(),
            position: 0,
            owner_account_id: None,
            is_auto: false,
            list_visibility: Default::default(),
        }];

        let rows = make_mailbox_rows(&mailboxes, &HashMap::new(), &labels, &HashSet::new(), false);
        assert!(rows[0].has_custom_color);
        assert_eq!(rows[0].color, slint::Color::from_rgb_u8(0x22, 0xc5, 0x5e));
        assert_eq!(
            scope_title(Scope::Folder(7), &mailboxes, &labels),
            MailTitle::Text("Projects".into())
        );
    }

    /// The Sent mailbox of `scope`, in the account named `context`.
    fn sent_mailbox(scope: Scope, context: &str) -> MailboxEntry {
        MailboxEntry {
            account_id: 3,
            folder_id: -1,
            parent_folder_id: -1,
            depth: 0,
            has_children: false,
            is_standard: true,
            is_selectable: true,
            can_create_children: false,
            can_rename: false,
            can_delete: false,
            can_hide: false,
            label: "Sent".into(),
            scope: Some(scope),
            context: context.into(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 0,
            mail_rights: Default::default(),
        }
    }

    #[test]
    fn the_strip_over_the_list_tells_of_the_open_folder_the_server_turned_down() {
        let sent = Scope::Account {
            account_id: 3,
            mailbox: StandardMailbox::Sent,
        };
        let mailboxes = [
            MailboxEntry {
                folder_id: 5,
                ..sent_mailbox(sent, "Person")
            },
            MailboxEntry {
                folder_id: 9,
                is_standard: false,
                ..sent_mailbox(Scope::Folder(9), "Person")
            },
        ];
        let refusals = HashMap::from([(9, "NO [NOPERM] Permission denied".to_owned())]);
        let refusal = |scope| open_folder_refusal(scope, &mailboxes, &refusals);
        assert_eq!(
            refusal(Scope::Folder(9)),
            Some((9, "NO [NOPERM] Permission denied"))
        );
        assert_eq!(refusal(sent), None);
        // An account's own Sent is a folder as well.
        let refusals = HashMap::from([(5, "NO Mailbox is busy".to_owned())]);
        assert_eq!(
            open_folder_refusal(sent, &mailboxes, &refusals),
            Some((5, "NO Mailbox is busy"))
        );
        // A list of the Sent mail of every account tells of no one folder.
        assert_eq!(
            open_folder_refusal(Scope::Unified(StandardMailbox::Sent), &mailboxes, &refusals),
            None
        );
    }

    #[test]
    fn sidebar_rows_name_standard_mailboxes_by_role() {
        let sent = Scope::Account {
            account_id: 3,
            mailbox: StandardMailbox::Sent,
        };
        // A folder of the account's own that is called Sent too.
        let folder = MailboxEntry {
            is_standard: false,
            ..sent_mailbox(Scope::Folder(9), "Person")
        };
        let rows = make_mailbox_rows(
            &[sent_mailbox(sent, "Person"), folder],
            &HashMap::new(),
            &[],
            &HashSet::new(),
            false,
        );
        assert_eq!(rows[0].role, MailboxRole::Sent);
        assert_eq!(rows[1].role, MailboxRole::None);
        assert_eq!(rows[1].label, "Sent");
    }

    #[test]
    fn standard_mailboxes_are_titled_by_role_and_folders_by_name() {
        let sent = |account_id| Scope::Account {
            account_id,
            mailbox: StandardMailbox::Sent,
        };
        // Account 4 is mail kept on this device, which names no account.
        let mailboxes = [
            sent_mailbox(sent(3), "Work / Personal"),
            sent_mailbox(sent(4), ""),
        ];
        let title = |scope| scope_title(scope, &mailboxes, &[]);
        let mailbox = |scope, account: &str| MailTitle::Mailbox {
            scope,
            account: account.into(),
        };
        assert_eq!(title(sent(3)), mailbox(sent(3), "Work / Personal"));
        assert_eq!(title(sent(4)), mailbox(sent(4), ""));
        // Not loaded yet: the mailbox alone.
        assert_eq!(title(sent(5)), mailbox(sent(5), ""));
        let unified = Scope::Unified(StandardMailbox::Drafts);
        assert_eq!(title(unified), mailbox(unified, ""));
        assert_eq!(title(Scope::Other), mailbox(Scope::Other, ""));
        assert_eq!(title(Scope::Snoozed), mailbox(Scope::Snoozed, ""));
        assert_eq!(title(Scope::Folder(9)), MailTitle::Text("Folder".into()));

        let parts = |title: MailTitle| {
            let (mailbox, text) = title.ui();
            (
                mailbox.role,
                mailbox.account.to_string(),
                mailbox.unified,
                text.to_string(),
            )
        };
        assert_eq!(
            parts(title(sent(3))),
            (
                MailboxRole::Sent,
                "Work / Personal".into(),
                false,
                String::new()
            )
        );
        assert_eq!(
            parts(title(unified)),
            (MailboxRole::Drafts, String::new(), true, String::new())
        );
        assert_eq!(
            parts(title(Scope::Important)),
            (MailboxRole::Important, String::new(), false, String::new())
        );
        assert_eq!(
            parts(title(Scope::Scheduled)),
            (MailboxRole::Scheduled, String::new(), false, String::new())
        );
        assert_eq!(
            parts(MailTitle::Text("Receipts".into())),
            (MailboxRole::None, String::new(), false, "Receipts".into())
        );
    }

    fn category_label(
        id: i64,
        name: &str,
        keyword: &str,
        is_auto: bool,
    ) -> flectar_mail_core::models::Label {
        flectar_mail_core::models::Label {
            id,
            name: name.into(),
            color: "#e0708a".into(),
            keyword: keyword.into(),
            position: 1000,
            owner_account_id: None,
            is_auto,
            list_visibility: Default::default(),
        }
    }

    #[test]
    fn automatic_categories_are_named_by_role_unless_they_were_renamed() {
        let labels = [
            category_label(1, "Marketing", "FlectarMailAutoMarketing", true),
            category_label(2, "News", "FlectarMailAutoNews", true),
            category_label(3, "Social", "FlectarMailAutoSocial", true),
            category_label(4, "Pitch", "FlectarMailAutoPitch", true),
            // Renamed: it keeps the name its user gave it.
            category_label(5, "Offers", "FlectarMailAutoMarketing", true),
            // A manual label that happens to be called Social.
            category_label(6, "Social", "Social", false),
            // Not seeded with a category's keyword.
            category_label(7, "News", "News", true),
        ];
        let roles = |rows: Vec<MailLabelRow>| {
            rows.iter()
                .map(|row| (row.id, row.role, row.name.to_string()))
                .collect::<Vec<_>>()
        };
        let expected = vec![
            (1, MailboxRole::Marketing, "Marketing".to_owned()),
            (2, MailboxRole::News, "News".to_owned()),
            (3, MailboxRole::Social, "Social".to_owned()),
            (4, MailboxRole::Pitch, "Pitch".to_owned()),
            (5, MailboxRole::None, "Offers".to_owned()),
            (6, MailboxRole::None, "Social".to_owned()),
            (7, MailboxRole::None, "News".to_owned()),
        ];
        // The picker and the chips of a conversation name them alike, and
        // the stored names stay as they are.
        assert_eq!(roles(project_label_rows(&labels, &[], None, "")), expected);
        assert_eq!(
            roles(applied_label_rows(&labels, &[1, 2, 3, 4, 5, 6, 7])),
            expected
        );
        assert_eq!(roles(make_label_rows(&labels, None, "")), expected);
    }

    #[test]
    fn a_category_is_found_by_the_name_the_window_shows() {
        let labels = [
            category_label(1, "Marketing", "FlectarMailAutoMarketing", true),
            category_label(2, "Offers", "FlectarMailAutoNews", true),
            category_label(3, "Travel", "Travel", false),
        ];
        let found = |query: &str| {
            project_label_rows(&labels, &[], None, query)
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>()
        };
        crate::sidebar_model::set_mailbox_names_for_test(&[
            (MailboxRole::Marketing, "Shown Marketing"),
            (MailboxRole::News, "Shown News"),
        ]);
        assert_eq!(found("shown"), [1]);
        assert_eq!(found("marketing"), [1]);
        // The renamed category is no longer called what its role is.
        assert_eq!(found("news"), Vec::<i32>::new());
        assert_eq!(found("offers"), [2]);
        crate::sidebar_model::set_mailbox_names_for_test(&[]);
        assert_eq!(found("shown"), Vec::<i32>::new());
    }

    #[test]
    fn a_conversation_names_its_categories_apart_from_its_other_labels() {
        let labels = [
            category_label(1, "Travel", "Travel", false),
            category_label(2, "Social", "FlectarMailAutoSocial", true),
            category_label(3, "Offers", "FlectarMailAutoMarketing", true),
            category_label(4, "Pitch", "FlectarMailAutoPitch", true),
        ];
        // Labels of other kinds, and a renamed category, are told by name.
        assert_eq!(label_summary(&[4, 3, 2, 1], &labels), "Travel · Offers");
        assert_eq!(
            label_categories(&[4, 3, 2, 1, 99], &labels),
            [MailboxRole::Social, MailboxRole::Pitch]
        );
        assert!(label_categories(&[1, 3], &labels).is_empty());
    }

    #[test]
    fn a_category_is_titled_by_its_role_and_other_labels_by_name() {
        let labels = [
            category_label(1, "Social", "FlectarMailAutoSocial", true),
            category_label(2, "Offers", "FlectarMailAutoMarketing", true),
            category_label(3, "Travel", "Travel", false),
        ];
        let title = |id, kind| scope_title(Scope::Label { kind, id }, &[], &labels);
        assert_eq!(
            title(1, LabelKind::Category),
            MailTitle::Category(Category::Social)
        );
        assert_eq!(
            title(2, LabelKind::Category),
            MailTitle::Text("Offers".into())
        );
        assert_eq!(
            title(3, LabelKind::Global),
            MailTitle::Text("Travel".into())
        );
        assert_eq!(
            title(9, LabelKind::Category),
            MailTitle::Text("Label".into())
        );

        let (mailbox, text) = title(1, LabelKind::Category).ui();
        assert_eq!(mailbox.role, MailboxRole::Social);
        assert_eq!(mailbox.account, "");
        assert!(!mailbox.unified);
        assert_eq!(text, "");
    }

    #[test]
    fn collapsed_sidebar_folder_hides_all_of_its_descendants() {
        let folder = |folder_id, parent_folder_id, depth, has_children, label: &str| MailboxEntry {
            account_id: 1,
            folder_id,
            parent_folder_id,
            depth,
            has_children,
            is_standard: false,
            is_selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            can_hide: false,
            label: label.into(),
            scope: Some(Scope::Folder(folder_id)),
            context: "Account".into(),
            detail: String::new(),
            avatar: String::new(),
            is_account: false,
            spam_trash_overlap: 0,
            count: 0,
            mail_rights: Default::default(),
        };
        let mailboxes = vec![
            folder(10, -1, 0, true, "Projects"),
            folder(11, 10, 1, true, "2026"),
            folder(12, 11, 2, false, "Launch"),
            folder(20, -1, 0, false, "Receipts"),
        ];

        let rows = make_mailbox_rows(
            &mailboxes,
            &HashMap::new(),
            &[],
            &HashSet::from([10]),
            false,
        );

        assert_eq!(
            rows.iter().map(|row| row.folder_id).collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert!(!rows[0].expanded);
    }

    #[test]
    fn collapsed_rows_add_up_the_unread_mail_they_hide() {
        let entry = |folder_id, parent_folder_id, has_children, scope, count| MailboxEntry {
            account_id: 1,
            folder_id,
            parent_folder_id,
            depth: usize::from(parent_folder_id >= 0),
            has_children,
            is_standard: matches!(scope, Some(Scope::Account { .. })),
            is_selectable: true,
            can_create_children: true,
            can_rename: true,
            can_delete: true,
            can_hide: false,
            label: String::new(),
            scope,
            context: "Account".into(),
            detail: String::new(),
            avatar: String::new(),
            is_account: scope.is_none(),
            spam_trash_overlap: 0,
            count,
            mail_rights: Default::default(),
        };
        let standard = |mailbox| {
            Some(Scope::Account {
                account_id: 1,
                mailbox,
            })
        };
        let mailboxes = vec![
            entry(-1, -1, false, None, 0),
            entry(1, -1, true, standard(StandardMailbox::Inbox), 4),
            entry(2, 1, false, Some(Scope::Folder(2)), 1),
            entry(-1, -1, false, standard(StandardMailbox::Starred), 3),
            entry(3, -1, false, standard(StandardMailbox::Drafts), 2),
            entry(4, -1, false, standard(StandardMailbox::Spam), 5),
            entry(5, -1, false, standard(StandardMailbox::Trash), 3),
            entry(10, -1, true, Some(Scope::Folder(10)), 0),
            entry(11, 10, true, Some(Scope::Folder(11)), 6),
            entry(12, 11, false, Some(Scope::Folder(12)), 7),
        ];
        let count = |rows: &[MailboxRow], scope: &str| {
            rows.iter()
                .find(|row| row.scope == scope)
                .map(|row| row.count.to_string())
                .unwrap()
        };

        let open = make_mailbox_rows(&mailboxes, &HashMap::new(), &[], &HashSet::new(), false);
        assert_eq!(count(&open, "Folder:10"), "");
        assert_eq!(count(&open, "Folder:11"), "6");
        // Starred is a view of other folders and Drafts counts drafts, so the
        // account adds up Inbox, its subfolder, Spam, Trash and the folder
        // tree.
        assert_eq!(open[0].count, "26");

        let collapsed = make_mailbox_rows(
            &mailboxes,
            &HashMap::new(),
            &[],
            &HashSet::from([1, 10]),
            false,
        );
        assert_eq!(count(&collapsed, "Account:1:Inbox"), "5");
        assert_eq!(count(&collapsed, "Folder:10"), "13");
        assert_eq!(collapsed[0].count, "26");
        assert!(collapsed.iter().all(|row| row.scope != "Folder:12"));

        // Leaving Spam and Trash out changes only the account's total: their
        // own rows still show their unread mail.
        let excluded = make_mailbox_rows(
            &mailboxes,
            &HashMap::new(),
            &[],
            &HashSet::from([1, 10]),
            true,
        );
        assert_eq!(excluded[0].count, "18");
        assert_eq!(count(&excluded, "Account:1:Spam"), "5");
        assert_eq!(count(&excluded, "Account:1:Trash"), "3");
        assert_eq!(count(&excluded, "Folder:10"), "13");
    }

    #[test]
    fn label_color_parses_hex_and_has_a_safe_fallback() {
        assert_eq!(
            label_color("#123abc"),
            slint::Color::from_rgb_u8(0x12, 0x3a, 0xbc)
        );
        assert_eq!(
            label_color("invalid"),
            slint::Color::from_rgb_u8(107, 114, 128)
        );
    }
}
