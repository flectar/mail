//! Keyboard targets for the visible mailbox projection, independent of widgets.

use crate::{MailListEntry, MailNavigationTarget};
use slint::{Model, ModelRc, SharedString};

/// The messages from `anchor` to `target` in the order the list shows them,
/// both included, for Shift to check them all (#710). Headers and the
/// messages of opened conversations are left out.
/// When the anchor isn't in the list, the range is the target alone, and
/// when the target isn't, it's empty.
pub(super) fn range(
    entries: &impl Model<Data = MailListEntry>,
    anchor: i32,
    target: i32,
) -> Vec<i32> {
    let ids = (0..entries.row_count())
        .filter_map(|index| entries.row_data(index))
        .filter(|entry| !entry.is_header && !entry.is_thread_child)
        .map(|entry| entry.email.id)
        .collect::<Vec<_>>();
    let Some(end) = ids.iter().position(|id| *id == target) else {
        return Vec::new();
    };
    let start = ids.iter().position(|id| *id == anchor).unwrap_or(end);
    ids[start.min(end)..=start.max(end)].to_vec()
}

/// The row to go on to once a message has left the list: `below` and `above`
/// are the rows around its place, the nearest first. `choice` is the one from
/// Settings, by its name, and "list" has none. The nearest unread message is
/// the one below when both are as far, and without any the choice is "next".
pub(super) fn after_removal<T: Copy>(
    choice: &str,
    below: &[T],
    above: &[T],
    unread: impl Fn(T) -> bool,
) -> Option<T> {
    let next = || below.first().or(above.first()).copied();
    match choice {
        "list" => None,
        "previous" => above.first().or(below.first()).copied(),
        "nextUnread" => (0..below.len().max(above.len()))
            .flat_map(|far| [below.get(far), above.get(far)])
            .flatten()
            .copied()
            .find(|row| unread(*row))
            .or_else(next),
        _ => next(),
    }
}

/// The message `movement` leads to. It starts at `current_id`, or at the open
/// message when that one isn't in the list. Without either, "kept" is none,
/// and all the others but "last" lead to the first message.
///
/// "next" and "previous" go `step` rows on. Headers count as rows, so that a
/// page is as long as it looks, but it always leads to another message.
/// "after:" and a choice from Settings leads where [`after_removal`] goes on to
/// when the message leaves. A conversation takes its opened messages with it,
/// and goes on to another conversation. After one of those messages it is the
/// next row, whatever the choice, and the one before it at the list's end.
///
/// "whole:" and any of these passes the opened messages by, and starts from
/// the conversation of one.
pub(super) fn target(
    entries: ModelRc<MailListEntry>,
    current_id: i32,
    movement: SharedString,
    step: i32,
) -> MailNavigationTarget {
    target_among(entries, current_id, movement, step, |_| false)
}

/// [`target`] in a list where the messages that `leaving` names are about to
/// go, and are no unread ones to go on to.
pub(super) fn target_among(
    entries: ModelRc<MailListEntry>,
    current_id: i32,
    movement: SharedString,
    step: i32,
    leaving: impl Fn(i32) -> bool,
) -> MailNavigationTarget {
    let none = MailNavigationTarget {
        id: -1,
        entry_index: -1,
        ..Default::default()
    };
    let whole = movement.strip_prefix("whole:");
    let movement = whole.unwrap_or(&movement);
    // Where the messages are among the rows.
    let mut rows = Vec::new();
    let mut opened = Vec::new();
    let mut current = None;
    let mut selected = None;
    for row in 0..entries.row_count() {
        let Some(entry) = entries.row_data(row) else {
            continue;
        };
        if !entry.is_header {
            let passed_by = whole.is_some() && entry.is_thread_child;
            if !passed_by {
                rows.push(row);
                opened.push(entry.is_thread_child);
            }
            // An opened message that is passed by comes after its conversation.
            let at = rows.len().checked_sub(1);
            if entry.email.selected {
                selected = at;
            }
            if entry.email.id == current_id && current.is_none() {
                current = at;
            }
        }
    }
    let current = current.or(selected);
    let step = step.max(1) as usize;
    let after = |choice: &str| {
        let index = current?;
        let (one, choice) = match opened[index] {
            true => (true, "next"),
            false => (false, choice),
        };
        let goes_on = |at: &usize| one || !opened[*at];
        let below = (index + 1..rows.len()).filter(goes_on).collect::<Vec<_>>();
        let above = (0..index).rev().filter(goes_on).collect::<Vec<_>>();
        after_removal(choice, &below, &above, |index| {
            entries
                .row_data(rows[index])
                .is_some_and(|entry| entry.email.unread && !leaving(entry.email.id))
        })
    };
    let index = match movement {
        "next" => current.map_or(0, |index| {
            let end = rows[index].saturating_add(step);
            let within = rows.partition_point(|row| *row <= end);
            (within - 1).max(index + 1).min(rows.len() - 1)
        }),
        "previous" => current.map_or(0, |index| {
            let start = rows[index].saturating_sub(step);
            let within = rows.partition_point(|row| *row < start);
            within.min(index.saturating_sub(1))
        }),
        "first" => 0,
        "last" => rows.len().saturating_sub(1),
        "kept" if current.is_none() => return none,
        movement => match movement.strip_prefix("after:") {
            Some(choice) => match after(choice) {
                Some(index) => index,
                None => return none,
            },
            None => current.unwrap_or(0),
        },
    };
    // A model can be backed by a dynamic source; tolerate a row disappearing
    // between the two reads instead of selecting an unrelated message.
    match rows.get(index).and_then(|row| entries.row_data(*row)) {
        Some(entry) if !entry.is_header => MailNavigationTarget {
            id: entry.email.id,
            entry_index: rows[index] as i32,
            checked: entry.email.checked,
        },
        _ => none,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_skips_headers() {
        let rows = vec![
            MailListEntry {
                is_header: true,
                ..Default::default()
            },
            MailListEntry {
                email: crate::EmailRow {
                    id: 2,
                    selected: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            MailListEntry {
                is_header: true,
                ..Default::default()
            },
            MailListEntry {
                email: crate::EmailRow {
                    id: 3,
                    checked: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        ];
        let model = ModelRc::new(slint::VecModel::from(rows));
        let next = target(model.clone(), -1, "next".into(), 1);
        assert_eq!(next.id, 3);
        assert_eq!(next.entry_index, 3);
        assert!(next.checked);
        assert_eq!(target(model.clone(), 3, "previous".into(), i32::MAX).id, 2);
        assert_eq!(target(model.clone(), 3, "first".into(), 0).id, 2);
        assert_eq!(target(model, 2, "last".into(), 1).id, 3);
        assert_eq!(target(ModelRc::default(), -1, "next".into(), 1).id, -1);
    }

    #[test]
    fn a_page_counts_headers_and_leads_to_another_message() {
        let entry = |id| MailListEntry {
            is_header: id == 0,
            email: crate::EmailRow {
                id,
                ..Default::default()
            },
            ..Default::default()
        };
        let rows = [0, 1, 2, 0, 3, 4, 0, 5].map(entry).to_vec();
        let model = ModelRc::new(slint::VecModel::from(rows));
        let to = |from, movement: &str, step| target(model.clone(), from, movement.into(), step).id;
        assert_eq!([1, 2, 3, 4].map(|step| to(1, "next", step)), [2, 2, 3, 4]);
        assert_eq!([1, 2, 6, 7].map(|step| to(2, "next", step)), [3, 3, 5, 5]);
        assert_eq!(
            [1, 2, 3, 6].map(|step| to(5, "previous", step)),
            [4, 4, 3, 1]
        );
        assert_eq!([1, 2, 9].map(|step| to(3, "previous", step)), [2, 2, 1]);
    }

    #[test]
    fn a_cursor_is_kept_on_its_message_or_the_open_one_only() {
        let row = |id, selected| MailListEntry {
            email: crate::EmailRow {
                id,
                selected,
                ..Default::default()
            },
            ..Default::default()
        };
        let kept = |cursor, open| {
            let rows = vec![row(1, false), row(2, open), row(3, false)];
            let model = ModelRc::new(slint::VecModel::from(rows));
            target(model, cursor, "kept".into(), 1).id
        };
        assert_eq!(kept(3, true), 3);
        assert_eq!(kept(9, true), 2);
        assert_eq!(kept(9, false), -1);
        // The keys start at the first message then.
        let model = ModelRc::new(slint::VecModel::from(vec![row(1, false), row(2, false)]));
        for movement in ["next", "previous", "first", "current"] {
            assert_eq!(target(model.clone(), 9, movement.into(), 1).id, 1);
        }
    }

    #[test]
    fn a_range_runs_in_list_order_either_way_and_skips_headers() {
        let row = |id| MailListEntry {
            email: crate::EmailRow {
                id,
                ..Default::default()
            },
            ..Default::default()
        };
        let header = || MailListEntry {
            is_header: true,
            ..Default::default()
        };
        // Oldest first or by date, the list's order is what counts, not ids.
        let model =
            slint::VecModel::from(vec![header(), row(30), row(10), header(), row(20), row(40)]);
        assert_eq!(range(&model, 10, 40), vec![10, 20, 40]);
        assert_eq!(range(&model, 40, 10), vec![10, 20, 40]);
        assert_eq!(range(&model, 20, 20), vec![20]);
        // An anchor no longer in the list leaves the target alone, and a
        // target that's gone leaves nothing.
        assert_eq!(range(&model, 99, 30), vec![30]);
        assert_eq!(range(&model, 30, 99), Vec::<i32>::new());
    }

    /// A list with the conversation 10, opened with its messages 101 and 102,
    /// then the unread conversation 20, opened as well, and 30.
    fn opened(marked: i32) -> ModelRc<MailListEntry> {
        let row = |id: i32, parent: i32| MailListEntry {
            email: crate::EmailRow {
                id,
                selected: id == marked,
                unread: id == 30,
                ..Default::default()
            },
            is_thread_child: parent != 0,
            parent_thread_id: parent,
            ..Default::default()
        };
        let message = |id: i32| -1 - id;
        ModelRc::new(slint::VecModel::from(vec![
            row(10, 0),
            row(message(101), 10),
            row(message(102), 10),
            row(20, 0),
            row(message(201), 20),
            row(message(202), 20),
            row(30, 0),
        ]))
    }

    #[test]
    fn the_keys_go_through_the_messages_of_an_opened_conversation() {
        let message = |id: i32| -1 - id;
        let to = |from, movement: &str| target(opened(-1), from, movement.into(), 1).id;
        assert_eq!(to(10, "next"), message(101));
        assert_eq!(to(message(101), "next"), message(102));
        assert_eq!(to(message(102), "next"), 20);
        assert_eq!(to(20, "previous"), message(102));
        assert_eq!(to(message(101), "kept"), message(101));
    }

    #[test]
    fn after_a_conversation_the_list_goes_on_to_another_one() {
        let to = |from, movement: &str| target(opened(-1), from, movement.into(), 1).id;
        assert_eq!(to(10, "after:next"), 20);
        assert_eq!(to(30, "after:previous"), 20);
        assert_eq!(to(10, "after:nextUnread"), 30);
        assert_eq!(to(30, "after:next"), 20);
        assert_eq!(to(10, "after:list"), -1);
    }

    #[test]
    fn after_an_opened_message_the_list_goes_on_to_the_next_row() {
        let message = |id: i32| -1 - id;
        let to = |from, movement: &str| target(opened(-1), from, movement.into(), 1).id;
        for choice in ["after:next", "after:previous", "after:nextUnread"] {
            assert_eq!(to(message(101), choice), message(102), "{choice}");
            assert_eq!(to(message(102), choice), 20, "{choice}");
        }
    }

    #[test]
    fn shift_passes_the_opened_messages_by() {
        let message = |id: i32| -1 - id;
        let to = |from, movement: &str| target(opened(-1), from, movement.into(), 1).id;
        assert_eq!(to(10, "whole:next"), 20);
        assert_eq!(to(message(101), "whole:next"), 20);
        assert_eq!(to(message(201), "whole:previous"), 10);
        assert_eq!(to(message(201), "whole:current"), 20);
        assert_eq!(to(20, "whole:last"), 30);
        assert_eq!(range(&opened(-1), 10, 30), [10, 20, 30]);
        // The open message counts as its conversation.
        let marked = opened(message(202));
        assert_eq!(target(marked, -1, "whole:kept".into(), 1).id, 20);
    }
}
