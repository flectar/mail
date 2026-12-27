//! Keyboard targets for the visible mailbox projection, independent of widgets.

use crate::{MailListEntry, MailNavigationTarget};
use slint::{Model, ModelRc, SharedString};

/// What the keys need to know of a message in the list.
pub(super) struct ListedMessage {
    pub(super) id: i32,
    pub(super) selected: bool,
    pub(super) checked: bool,
}

/// The messages from `anchor` to `target` in the order the list shows `ids`,
/// both included, for Shift to check them all (#710). When the anchor isn't
/// in the list, the range is the target alone, and when the target isn't,
/// it's empty.
pub(super) fn range(ids: &[i32], anchor: i32, target: i32) -> Vec<i32> {
    let Some(end) = ids.iter().position(|id| *id == target) else {
        return Vec::new();
    };
    let start = ids.iter().position(|id| *id == anchor).unwrap_or(end);
    ids[start.min(end)..=start.max(end)].to_vec()
}

/// The message `movement` leads to. It starts at `current_id`, or at the open
/// message when that one isn't in the list. Without either, "kept" is none,
/// and all the others but "last" lead to the first message.
///
/// "next" and "previous" go `step` rows on. Headers count as rows, so that a
/// page is as long as it looks, but it always leads to another message.
pub(super) fn target(
    entries: ModelRc<MailListEntry>,
    current_id: i32,
    movement: SharedString,
    step: i32,
) -> MailNavigationTarget {
    let message = |row| {
        entries
            .row_data(row)
            .filter(|entry| !entry.is_header)
            .map(|entry| ListedMessage {
                id: entry.email.id,
                selected: entry.email.selected,
                checked: entry.email.checked,
            })
    };
    target_among(entries.row_count(), message, current_id, &movement, step)
}

/// As [`target`], among `count` rows whose messages `message` tells of. A
/// header has none.
pub(super) fn target_among(
    count: usize,
    message: impl Fn(usize) -> Option<ListedMessage>,
    current_id: i32,
    movement: &str,
    step: i32,
) -> MailNavigationTarget {
    let none = MailNavigationTarget {
        id: -1,
        entry_index: -1,
        ..Default::default()
    };
    // Where the messages are among the rows.
    let mut rows = Vec::new();
    let mut current = None;
    let mut selected = None;
    for row in 0..count {
        let Some(message) = message(row) else {
            continue;
        };
        if message.selected {
            selected = Some(rows.len());
        }
        if message.id == current_id && current.is_none() {
            current = Some(rows.len());
        }
        rows.push(row);
    }
    let current = current.or(selected);
    let step = step.max(1) as usize;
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
        _ => current.unwrap_or(0),
    };
    // A model can be backed by a dynamic source; tolerate a row disappearing
    // between the two reads instead of selecting an unrelated message.
    match rows.get(index).and_then(|row| message(*row)) {
        Some(message) => MailNavigationTarget {
            id: message.id,
            entry_index: rows[index] as i32,
            checked: message.checked,
        },
        None => none,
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
    fn a_range_runs_in_list_order_either_way() {
        // Oldest first or by date, the list's order is what counts, not ids.
        let ids = [30, 10, 20, 40];
        assert_eq!(range(&ids, 10, 40), vec![10, 20, 40]);
        assert_eq!(range(&ids, 40, 10), vec![10, 20, 40]);
        assert_eq!(range(&ids, 20, 20), vec![20]);
        // An anchor no longer in the list leaves the target alone, and a
        // target that's gone leaves nothing.
        assert_eq!(range(&ids, 99, 30), vec![30]);
        assert_eq!(range(&ids, 30, 99), Vec::<i32>::new());
    }
}
