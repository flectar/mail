//! Date sections for the virtualized mailbox list.

use crate::{EmailRow, MailListEntry, mail::MailMessage, mail_view_model::same_email_row};
use chrono::{DateTime, Datelike, Duration, Local, Utc, Weekday};
use flectar_mail_core::models::ListOrder;
use std::collections::{HashMap, HashSet};

/// Conversations whose individual messages are unrolled inline beneath their
/// summary row in the mail list.
#[derive(Default)]
pub(super) struct ExpandedThreads {
    /// Parent conversation row id -> lightweight child messages (chronological).
    threads: HashMap<i32, Vec<MailMessage>>,
}

impl ExpandedThreads {
    pub fn clear(&mut self) {
        self.threads.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.threads.is_empty()
    }

    pub fn is_expanded(&self, thread_row_id: i32) -> bool {
        self.threads.contains_key(&thread_row_id)
    }

    pub fn expand(&mut self, thread_row_id: i32, messages: Vec<MailMessage>) {
        self.threads.insert(thread_row_id, messages);
    }

    pub fn collapse(&mut self, thread_row_id: i32) -> bool {
        self.threads.remove(&thread_row_id).is_some()
    }

    pub fn expanded_ids(&self) -> Vec<i32> {
        self.threads.keys().copied().collect()
    }

    pub fn retain_visible(&mut self, visible_ids: &HashSet<i32>) {
        self.threads.retain(|id, _| visible_ids.contains(id));
    }

    pub fn messages(&self, thread_row_id: i32) -> Option<&[MailMessage]> {
        self.threads.get(&thread_row_id).map(Vec::as_slice)
    }

    /// Updates cached child rows when the active conversation reloads or
    /// changes read/draft state.
    pub fn sync_from_conversation(&mut self, owner_id: i32, conversation_messages: &[MailMessage]) {
        if !self.threads.contains_key(&owner_id) {
            return;
        }
        if conversation_messages.len() <= 1 {
            self.threads.remove(&owner_id);
            return;
        }
        let mut updated = conversation_messages
            .iter()
            .map(|message| {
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
            })
            .collect::<Vec<_>>();
        updated.sort_by_key(|message| (message.date_ms, message.id));
        self.threads.insert(owner_id, updated);
    }
}

/// Inserts unrolled child message entries directly after each expanded
/// conversation row, keeping monotonic `email_index` values and ensuring only
/// one row (either parent or chosen child) is marked selected.
pub(super) fn expand_thread_entries(
    entries: Vec<MailListEntry>,
    expanded_children: &HashMap<i32, Vec<EmailRow>>,
    selected_child: Option<(i32, i32)>,
) -> Vec<MailListEntry> {
    if expanded_children.is_empty() {
        return entries;
    }
    let extra: usize = expanded_children.values().map(Vec::len).sum();
    let mut out = Vec::with_capacity(entries.len() + extra);
    let mut display_index = 0usize;
    for mut entry in entries {
        if entry.is_header {
            out.push(entry);
            continue;
        }
        let parent_id = entry.email.id;
        let group_key = entry.group_key.clone();
        entry.email_index = i32::try_from(display_index).unwrap_or(i32::MAX);
        display_index += 1;

        let Some(children) = expanded_children
            .get(&parent_id)
            .filter(|children| entry.email.message_count > 1 && !children.is_empty())
        else {
            out.push(entry);
            continue;
        };

        entry.thread_expanded = true;
        if selected_child.is_some_and(|(parent, _)| parent == parent_id) {
            entry.email.selected = false;
        }
        out.push(entry);

        let last = children.len() - 1;
        for (idx, child) in children.iter().enumerate() {
            let child_message_id = child.id;
            let mut row = child.clone();
            row.id = parent_id;
            row.selected = selected_child == Some((parent_id, child_message_id));
            row.checked = false;
            out.push(MailListEntry {
                is_header: false,
                group_key: group_key.clone(),
                group_kind: "".into(),
                group_count: 0,
                expanded: false,
                email_index: i32::try_from(display_index).unwrap_or(i32::MAX),
                email: row,
                is_thread_child: true,
                parent_thread_id: parent_id,
                thread_message_id: child_message_id,
                thread_expanded: false,
                is_last_thread_child: idx == last,
            });
            display_index += 1;
        }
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
            is_thread_child: false,
            parent_thread_id: -1,
            thread_message_id: -1,
            thread_expanded: false,
            is_last_thread_child: false,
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
        is_thread_child: false,
        parent_thread_id: -1,
        thread_message_id: -1,
        thread_expanded: false,
        is_last_thread_child: false,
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
        is_thread_child: false,
        parent_thread_id: -1,
        thread_message_id: -1,
        thread_expanded: false,
        is_last_thread_child: false,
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
        is_thread_child: false,
        parent_thread_id: -1,
        thread_message_id: -1,
        thread_expanded: false,
        is_last_thread_child: false,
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
        is_thread_child: false,
        parent_thread_id: -1,
        thread_message_id: -1,
        thread_expanded: false,
        is_last_thread_child: false,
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
        && a.thread_message_id == b.thread_message_id
        && a.thread_expanded == b.thread_expanded
        && a.is_last_thread_child == b.is_last_thread_child
        && (a.is_header || same_email_row(&a.email, &b.email))
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum MailListEntryKey {
    Section(slint::SharedString),
    Message(i32),
    ThreadChild(i32, i32),
}

pub(super) fn mail_list_entry_key(entry: &MailListEntry) -> MailListEntryKey {
    if entry.is_header {
        MailListEntryKey::Section(entry.group_key.clone())
    } else if entry.is_thread_child {
        MailListEntryKey::ThreadChild(entry.parent_thread_id, entry.thread_message_id)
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
    fn expanding_a_thread_inserts_children_and_moves_selection_highlight() {
        let parent_a = EmailRow {
            id: 10,
            message_count: 2,
            selected: true,
            ..Default::default()
        };
        let parent_b = EmailRow {
            id: 20,
            message_count: 1,
            ..Default::default()
        };
        let base = vec![
            message_entry(&parent_a, 0, "day:2026-01-05"),
            message_entry(&parent_b, 1, "day:2026-01-05"),
        ];
        // Child message id 20 intentionally matches parent_b's thread id to
        // verify list entry keys remain distinct.
        let mut expanded = HashMap::new();
        expanded.insert(
            10,
            vec![
                EmailRow {
                    id: 20,
                    sender: "Alice".into(),
                    ..Default::default()
                },
                EmailRow {
                    id: 21,
                    sender: "Bob".into(),
                    ..Default::default()
                },
            ],
        );
        let out = expand_thread_entries(base, &expanded, Some((10, 21)));
        assert_eq!(out.len(), 4);
        assert!(out[0].thread_expanded);
        assert!(!out[0].email.selected);
        assert_eq!(out[0].email_index, 0);

        assert!(out[1].is_thread_child);
        assert_eq!(out[1].parent_thread_id, 10);
        assert_eq!(out[1].thread_message_id, 20);
        assert!(!out[1].is_last_thread_child);
        assert!(!out[1].email.selected);
        assert_eq!(out[1].email_index, 1);

        assert!(out[2].is_thread_child);
        assert_eq!(out[2].parent_thread_id, 10);
        assert_eq!(out[2].thread_message_id, 21);
        assert!(out[2].is_last_thread_child);
        assert!(out[2].email.selected);
        assert_eq!(out[2].email_index, 2);

        assert!(!out[3].is_thread_child);
        assert_eq!(out[3].email.id, 20);
        assert_eq!(out[3].email_index, 3);
        assert_ne!(mail_list_entry_key(&out[1]), mail_list_entry_key(&out[3]));
    }
}
