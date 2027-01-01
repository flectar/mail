//! Date sections for the virtualized mailbox list.

use crate::{EmailRow, MailListEntry, mail::MailMessage, mail_view_model::same_email_row};
use chrono::{DateTime, Datelike, Duration, Local, Utc, Weekday};
use flectar_mail_core::models::ListOrder;
use std::collections::{HashMap, HashSet};

/// Puts the opened messages of each conversation in `opened`, by its row, below
/// that row. Of a conversation and its messages only one row is selected, the
/// one of `marked`, a conversation's row and a message of it.
pub(super) fn add_opened_messages(
    entries: Vec<MailListEntry>,
    mut opened: HashMap<i32, Vec<EmailRow>>,
    marked: Option<(i32, i32)>,
) -> Vec<MailListEntry> {
    if opened.is_empty() {
        return entries;
    }
    let more: usize = opened.values().map(Vec::len).sum();
    let mut out = Vec::with_capacity(entries.len() + more);
    let mut added = 0;
    for mut entry in entries {
        if entry.is_header {
            out.push(entry);
            continue;
        }
        let conversation = entry.email.id;
        entry.email_index += added;
        let Some(messages) = opened.remove(&conversation) else {
            out.push(entry);
            continue;
        };
        let marked = marked
            .filter(|(row, _)| *row == conversation)
            .map(|(_, message)| crate::opened_threads::row_id(message))
            .filter(|marked| messages.iter().any(|message| message.id == *marked));
        entry.thread_expanded = true;
        entry.email.selected &= marked.is_none();
        let (group, mut at) = (entry.group_key.clone(), entry.email_index);
        out.push(entry);
        let count = i32::try_from(messages.len()).unwrap_or(i32::MAX);
        for (index, mut message) in (1..).zip(messages) {
            at += 1;
            message.selected = marked == Some(message.id);
            message.show_account_marker = false;
            out.push(MailListEntry {
                group_key: group.clone(),
                email_index: at,
                email: message,
                is_thread_child: true,
                parent_thread_id: conversation,
                thread_message_index: index,
                thread_message_count: count,
                ..Default::default()
            });
        }
        added += count;
    }
    out
}

/// The closed date sections. A section opens and closes at once: its rows
/// join or leave the list in one change, so the list only ever builds the
/// rows it shows.
#[derive(Default)]
pub(super) struct MailGroupState {
    pub collapsed: HashSet<String>,
}

impl MailGroupState {
    pub fn clear(&mut self) {
        self.collapsed.clear();
    }

    /// Opens a closed section or closes an open one, and returns whether it
    /// is open now.
    pub fn toggle(&mut self, key: &str) -> bool {
        let opened = self.collapsed.remove(key);
        if !opened {
            self.collapsed.insert(key.to_owned());
        }
        opened
    }

    pub fn reveal(&mut self, key: &str) {
        self.collapsed.remove(key);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DateGroup {
    key: String,
    kind: &'static str,
}

fn date_group(timestamp_ms: i64, now: DateTime<Local>, first_weekday: Weekday) -> DateGroup {
    let Some(date) = DateTime::<Utc>::from_timestamp_millis(timestamp_ms)
        .map(|date| date.with_timezone(&Local))
        .filter(|_| timestamp_ms > 0)
    else {
        return DateGroup {
            key: "unknown".into(),
            kind: "unknown",
        };
    };
    let day = date.date_naive();
    let today = now.date_naive();
    let yesterday = today - Duration::days(1);
    let this_week = crate::calendar::start_of_week(today, first_weekday);
    let last_week = this_week - Duration::days(7);
    let (previous_year, previous_month) = if now.month() == 1 {
        (now.year() - 1, 12)
    } else {
        (now.year(), now.month() - 1)
    };

    let (key, kind) = if day >= today {
        (format!("day:{today}"), "today")
    } else if day == yesterday {
        (format!("day:{yesterday}"), "yesterday")
    } else if day >= this_week {
        (format!("week:{this_week}"), "this-week")
    } else if day >= last_week {
        (format!("week:{last_week}"), "last-week")
    } else if date.year() == now.year() && date.month() == now.month() {
        (format!("month:{}-{:02}", date.year(), date.month()), "this-month")
    } else if date.year() == previous_year && date.month() == previous_month {
        (format!("month:{}-{:02}", date.year(), date.month()), "last-month")
    } else {
        (format!("month:{}-{:02}", date.year(), date.month()), "month")
    };
    DateGroup { key, kind }
}

pub(super) fn mail_group_key(
    timestamp_ms: i64,
    now: DateTime<Local>,
    first_weekday: Weekday,
) -> String {
    date_group(timestamp_ms, now, first_weekday).key
}

/// The list's rows with the date sections of `order` around them, for weeks
/// that start on `first_weekday`. The sections run from the list's start, so
/// oldest first they begin with the older mail and end with today's.
pub(super) fn project_mail_list<M: std::borrow::Borrow<MailMessage>>(
    messages: &[M],
    rows: &[EmailRow],
    groups: &MailGroupState,
    group_by_date: bool,
    order: ListOrder,
    now: DateTime<Local>,
    first_weekday: Weekday,
) -> Vec<MailListEntry> {
    debug_assert_eq!(messages.len(), rows.len());
    if !group_by_date {
        return rows
            .iter()
            .enumerate()
            .map(|(index, email)| message_entry(email, index, ""))
            .collect();
    }

    // Keep source order within each section. A late sync can briefly deliver
    // rows out of date order, so gather by key and sort the sections by the
    // message nearest the list's start before flattening.
    let mut ordered = Vec::<(DateGroup, i64, Vec<&EmailRow>)>::new();
    let mut group_indices = HashMap::<String, usize>::new();
    let mut older_rows = Vec::new();
    for (message, row) in messages.iter().zip(rows) {
        let message = std::borrow::Borrow::borrow(message);
        let group = date_group(message.date_ms, now, first_weekday);
        // Only recent calendar sections are accordions. Older and undated
        // mail stays visible as one flat run, regardless of collapse state.
        if matches!(group.kind, "last-month" | "month" | "unknown") {
            older_rows.push(row);
            continue;
        }
        if let Some(&index) = group_indices.get(&group.key) {
            let (_, first, group_rows) = &mut ordered[index];
            *first = match order {
                ListOrder::NewestFirst => (*first).max(message.date_ms),
                ListOrder::OldestFirst => (*first).min(message.date_ms),
            };
            group_rows.push(row);
        } else {
            group_indices.insert(group.key.clone(), ordered.len());
            ordered.push((group, message.date_ms, vec![row]));
        }
    }
    match order {
        ListOrder::NewestFirst => ordered.sort_by_key(|(_, first, _)| std::cmp::Reverse(*first)),
        ListOrder::OldestFirst => ordered.sort_by_key(|(_, first, _)| *first),
    }

    let mut entries = Vec::with_capacity(rows.len() + ordered.len());
    let mut display_index = 0;
    // The older mail is at the list's old end, its start when oldest first.
    if order == ListOrder::OldestFirst {
        push_flat(
            &mut entries,
            &mut display_index,
            std::mem::take(&mut older_rows),
        );
    }
    for (group, _, group_rows) in ordered {
        let collapsed = groups.collapsed.contains(&group.key);
        entries.push(MailListEntry {
            is_header: true,
            group_key: group.key.clone().into(),
            group_kind: group.kind.into(),
            group_count: i32::try_from(group_rows.len()).unwrap_or(i32::MAX),
            expanded: !collapsed,
            email_index: -1,
            email: EmailRow::default(),
            ..Default::default()
        });
        if collapsed {
            display_index += group_rows.len();
            continue;
        }
        for row in group_rows {
            entries.push(message_entry(row, display_index, &group.key));
            display_index += 1;
        }
    }
    push_flat(&mut entries, &mut display_index, older_rows);
    entries
}

/// Rows without a section, which stay shown whatever is collapsed.
fn push_flat(entries: &mut Vec<MailListEntry>, display_index: &mut usize, rows: Vec<&EmailRow>) {
    for row in rows {
        entries.push(message_entry(row, *display_index, ""));
        *display_index += 1;
    }
}

/// Starts a list opened further down, offering the rows before. It is a
/// header, which keyboard navigation passes over.
pub(super) fn earlier_entry() -> MailListEntry {
    MailListEntry {
        is_header: true,
        group_key: "earlier".into(),
        group_kind: "earlier".into(),
        group_count: 0,
        expanded: false,
        email_index: -1,
        email: EmailRow::default(),
        ..Default::default()
    }
}

/// Ends a list whose older unread mail is only on the server, or starts one
/// shown oldest first, saying how much. It is a header, which keyboard
/// navigation passes over.
pub(super) fn server_only_entry(count: u32) -> MailListEntry {
    MailListEntry {
        is_header: true,
        group_key: "server-only".into(),
        group_kind: "server-only".into(),
        group_count: i32::try_from(count).unwrap_or(i32::MAX),
        expanded: false,
        email_index: -1,
        email: EmailRow::default(),
        ..Default::default()
    }
}

/// Ends a list of search results whose rows are all here: the search of the
/// servers past them. It is a header, which keyboard navigation passes over.
pub(super) fn server_search_entry() -> MailListEntry {
    MailListEntry {
        is_header: true,
        group_key: "server-search".into(),
        group_kind: "server-search".into(),
        group_count: 0,
        expanded: false,
        email_index: -1,
        email: EmailRow::default(),
        ..Default::default()
    }
}

fn message_entry(row: &EmailRow, index: usize, group_key: &str) -> MailListEntry {
    MailListEntry {
        is_header: false,
        group_key: group_key.into(),
        group_kind: "".into(),
        group_count: 0,
        expanded: false,
        email_index: i32::try_from(index).unwrap_or(i32::MAX),
        email: row.clone(),
        ..Default::default()
    }
}

pub(super) fn same_mail_list_entry(a: &MailListEntry, b: &MailListEntry) -> bool {
    a.is_header == b.is_header
        && a.group_key == b.group_key
        && a.group_kind == b.group_kind
        && a.group_count == b.group_count
        && a.expanded == b.expanded
        && a.email_index == b.email_index
        && a.is_thread_child == b.is_thread_child
        && a.parent_thread_id == b.parent_thread_id
        && a.thread_message_index == b.thread_message_index
        && a.thread_message_count == b.thread_message_count
        && a.thread_expanded == b.thread_expanded
        && (a.is_header || same_email_row(&a.email, &b.email))
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum MailListEntryKey {
    Section(slint::SharedString),
    Message(i32),
}

pub(super) fn mail_list_entry_key(entry: &MailListEntry) -> MailListEntryKey {
    if entry.is_header {
        MailListEntryKey::Section(entry.group_key.clone())
    } else {
        MailListEntryKey::Message(entry.email.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone};

    fn local_day(year: i32, month: u32, day: u32) -> DateTime<Local> {
        let naive = NaiveDate::from_ymd_opt(year, month, day)
            .unwrap()
            .and_hms_opt(12, 0, 0)
            .unwrap();
        Local.from_local_datetime(&naive).single().unwrap()
    }

    #[test]
    fn calendar_boundaries_keep_yesterday_and_last_week_distinct() {
        let now = local_day(2026, 1, 5); // Monday, after a year boundary.
        let group = |date: DateTime<Local>| date_group(date.timestamp_millis(), now, Weekday::Mon);
        assert_eq!(group(local_day(2026, 1, 5)).kind, "today");
        assert_eq!(group(local_day(2026, 1, 4)).kind, "yesterday");
        assert_eq!(group(local_day(2025, 12, 30)).kind, "last-week");
        assert_eq!(group(local_day(2025, 12, 20)).kind, "last-month");
        assert_eq!(group(local_day(2025, 11, 20)).key, "month:2025-11");
    }

    #[test]
    fn week_sections_start_on_the_first_weekday() {
        let now = local_day(2026, 1, 7); // Wednesday.
        let kind = |date: DateTime<Local>, first_weekday| {
            date_group(date.timestamp_millis(), now, first_weekday).kind
        };
        let sunday = local_day(2026, 1, 4);
        assert_eq!(kind(sunday, Weekday::Mon), "last-week");
        assert_eq!(kind(sunday, Weekday::Sun), "this-week");
        let saturday = local_day(2026, 1, 3);
        assert_eq!(kind(saturday, Weekday::Sun), "last-week");
        assert_eq!(kind(saturday, Weekday::Sat), "this-week");
        let sunday_before = local_day(2025, 12, 28);
        assert_eq!(kind(sunday_before, Weekday::Mon), "last-month");
        assert_eq!(kind(sunday_before, Weekday::Sun), "last-week");
    }

    #[test]
    fn collapsed_sections_keep_headers_and_other_messages_in_order() {
        let now = local_day(2026, 1, 5);
        let mut messages = crate::mail::fixture_messages();
        messages.truncate(3);
        messages[0].date_ms = now.timestamp_millis();
        messages[1].date_ms = now.timestamp_millis();
        messages[2].date_ms = local_day(2025, 12, 30).timestamp_millis();
        let rows = messages
            .iter()
            .map(|message| EmailRow { id: message.id, ..Default::default() })
            .collect::<Vec<_>>();
        let today_key = mail_group_key(messages[0].date_ms, now, Weekday::Mon);
        let mut groups = MailGroupState::default();

        let expanded = project_mail_list(
            &messages,
            &rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(expanded.iter().filter(|entry| entry.is_header).count(), 2);
        assert_eq!(expanded[0].group_count, 2);
        assert_eq!(expanded[1].email_index, 0);
        assert_eq!(expanded[2].email_index, 1);
        assert_eq!(expanded[4].email.id, messages[2].id);

        // Closing, the section's rows leave the list at once.
        assert!(!groups.toggle(&today_key));
        let closed = project_mail_list(
            &messages,
            &rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(closed.len(), 3);
        assert_eq!(closed[0].group_count, 2);
        assert!(!closed[0].expanded);
        assert_eq!(closed[2].email_index, 2);

        // Opening, they come back at once, as they were.
        assert!(groups.toggle(&today_key));
        let reopened = project_mail_list(
            &messages,
            &rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(reopened.len(), expanded.len());
        assert!(
            reopened
                .iter()
                .zip(&expanded)
                .all(|(a, b)| same_mail_list_entry(a, b))
        );

        groups.toggle(&today_key);
        groups.reveal(&today_key);
        let revealed = project_mail_list(
            &messages,
            &rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(revealed.len(), 5);
        assert!(revealed[0].expanded);

        let reordered_messages = vec![messages[2].clone(), messages[0].clone(), messages[1].clone()];
        let reordered_rows = vec![rows[2].clone(), rows[0].clone(), rows[1].clone()];
        let reordered = project_mail_list(
            &reordered_messages,
            &reordered_rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(reordered[1].email.id, messages[0].id);
        assert_eq!(reordered[1].email_index, 0);
        assert_eq!(reordered[4].email.id, messages[2].id);
        assert_eq!(reordered[4].email_index, 2);
    }

    #[test]
    fn ungrouped_mode_ignores_section_state() {
        let now = local_day(2026, 1, 5);
        let mut messages = crate::mail::fixture_messages();
        messages.truncate(2);
        let mut groups = MailGroupState::default();
        groups.toggle(&mail_group_key(messages[0].date_ms, now, Weekday::Mon));
        let rows = messages
            .iter()
            .map(|message| EmailRow { id: message.id, ..Default::default() })
            .collect::<Vec<_>>();
        let entries = project_mail_list(
            &messages,
            &rows,
            &groups,
            false,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|entry| !entry.is_header));
    }

    #[test]
    fn oldest_first_lists_start_with_older_mail_and_end_with_today() {
        let now = local_day(2026, 9, 30);
        // Oldest first, as the list loads them.
        let dates = [
            local_day(2026, 7, 30),
            local_day(2026, 8, 30),
            local_day(2026, 9, 1),
            local_day(2026, 9, 24),
            local_day(2026, 9, 28),
            local_day(2026, 9, 29),
            now,
        ];
        let mut messages = vec![crate::mail::fixture_messages()[0].clone(); dates.len()];
        for (index, (message, date)) in messages.iter_mut().zip(dates).enumerate() {
            message.id = index as i32;
            message.date_ms = date.timestamp_millis();
        }
        let rows = messages
            .iter()
            .map(|message| EmailRow {
                id: message.id,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let entries = project_mail_list(
            &messages,
            &rows,
            &MailGroupState::default(),
            true,
            ListOrder::OldestFirst,
            now,
            Weekday::Mon,
        );
        // The older mail starts the list, without a section.
        assert!(
            entries[..2]
                .iter()
                .all(|entry| !entry.is_header && entry.group_key.is_empty())
        );
        let sections = entries
            .iter()
            .filter(|entry| entry.is_header)
            .map(|entry| entry.group_kind.to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            sections,
            ["this-month", "last-week", "this-week", "yesterday", "today"]
        );
        // The rows keep the list's order, which keyboard navigation follows.
        let shown = entries
            .iter()
            .filter(|entry| !entry.is_header)
            .map(|entry| (entry.email.id, entry.email_index))
            .collect::<Vec<_>>();
        assert_eq!(
            shown,
            (0..dates.len() as i32)
                .map(|index| (index, index))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn collapsing_all_recent_sections_keeps_older_mail_in_a_flat_tail() {
        let now = local_day(2026, 9, 30);
        let dates = [
            now.timestamp_millis(),
            local_day(2026, 9, 29).timestamp_millis(),
            local_day(2026, 9, 28).timestamp_millis(),
            local_day(2026, 9, 24).timestamp_millis(),
            local_day(2026, 9, 1).timestamp_millis(),
            local_day(2026, 8, 30).timestamp_millis(),
            local_day(2026, 7, 30).timestamp_millis(),
            0,
        ];
        let mut messages = vec![crate::mail::fixture_messages()[0].clone(); dates.len()];
        let mut groups = MailGroupState::default();
        for (index, (message, date)) in messages.iter_mut().zip(dates).enumerate() {
            message.id = index as i32;
            message.date_ms = date;
            // Include stale collapse state for older months as well.
            let key = mail_group_key(date, now, Weekday::Mon);
            groups.toggle(&key);
        }
        let rows = messages
            .iter()
            .map(|message| EmailRow {
                id: message.id,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let entries = project_mail_list(
            &messages,
            &rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(entries.len(), 8);
        assert!(
            entries[..5]
                .iter()
                .all(|entry| entry.is_header && !entry.expanded)
        );
        for (index, entry) in entries[5..].iter().enumerate() {
            assert!(!entry.is_header);
            assert!(entry.group_key.is_empty());
            assert_eq!(entry.email.id, (index + 5) as i32);
            assert_eq!(entry.email_index, (index + 5) as i32);
        }

        groups.clear();
        let expanded = project_mail_list(
            &messages,
            &rows,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(expanded.iter().filter(|entry| entry.is_header).count(), 5);
        assert_eq!(
            expanded.iter().filter(|entry| !entry.is_header).count(),
            dates.len()
        );
    }

    #[test]
    fn opened_messages_come_below_their_conversation_and_take_the_mark() {
        let conversation = |id, selected| EmailRow {
            id,
            selected,
            message_count: 2,
            ..Default::default()
        };
        let list = [
            message_entry(&conversation(10, true), 4, "day:2026-01-05"),
            earlier_entry(),
            message_entry(&conversation(20, false), 9, "day:2026-01-05"),
        ];
        // The number of a message can be that of another conversation.
        let messages = [20, 21].map(|id| EmailRow {
            id: crate::opened_threads::row_id(id),
            ..Default::default()
        });
        let opened = HashMap::from([(10, messages.to_vec())]);
        let out = add_opened_messages(list.to_vec(), opened.clone(), Some((10, 21)));

        let ids: Vec<_> = out.iter().map(|entry| entry.email.id).collect();
        assert_eq!(ids, [10, -21, -22, 0, 20]);
        let marked = |out: &[MailListEntry]| {
            let marked = out.iter().filter(|entry| entry.email.selected);
            marked.map(|entry| entry.email.id).collect::<Vec<_>>()
        };
        assert_eq!(marked(&out), [-22]);
        // What a closed section holds before them counts.
        let places = [0, 1, 2, 4].map(|index| out[index].email_index);
        assert_eq!(places, [4, 5, 6, 11]);
        let of = |entry: &MailListEntry| (entry.thread_message_index, entry.thread_message_count);
        assert_eq!([of(&out[1]), of(&out[2])], [(1, 2), (2, 2)]);
        assert!(out[0].thread_expanded && !out[4].thread_expanded);
        assert!(out[1].is_thread_child && !out[4].is_thread_child);
        let keys: HashSet<_> = out.iter().map(|e| format!("{:?}", e.email.id)).collect();
        assert_eq!(keys.len(), out.len());

        // Nobody chose one of the messages.
        assert_eq!(
            marked(&add_opened_messages(list.to_vec(), opened, None)),
            [10]
        );
    }
}
