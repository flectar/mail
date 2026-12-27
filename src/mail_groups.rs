//! Date sections for the virtualized mailbox list.

use crate::{EmailRow, MailListEntry, mail::MailMessage, mail_list_model::ListRow};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use flectar_mail_core::models::ListOrder;
use slint::SharedString;
use std::collections::HashSet;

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

/// When the sections of recent mail start, in ms since the epoch: today's,
/// yesterday's, those of this week, last week and this month. A message is in
/// the first of them that started by its time.
fn section_starts(now: DateTime<Local>, first_weekday: Weekday) -> [i64; 5] {
    let today = now.date_naive();
    let this_week = crate::calendar::start_of_week(today, first_weekday);
    [
        today,
        today - Duration::days(1),
        this_week,
        this_week - Duration::days(7),
        today.with_day(1).unwrap_or(today),
    ]
    .map(|day| day_start(&Local, day))
}

/// The first moment of `day`. Where the clocks go forward at midnight, that
/// is later than midnight, which the day doesn't have.
fn day_start(zone: &impl TimeZone, day: NaiveDate) -> i64 {
    let midnight = day.and_time(NaiveTime::MIN);
    (0..48 * 60)
        .find_map(|minutes| {
            zone.from_local_datetime(&(midnight + Duration::minutes(minutes)))
                .earliest()
        })
        .map_or(i64::MAX, |start| start.timestamp_millis())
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
    groups: &MailGroupState,
    group_by_date: bool,
    order: ListOrder,
    now: DateTime<Local>,
    first_weekday: Weekday,
) -> Vec<ListRow> {
    let messages = messages
        .iter()
        .map(<M as std::borrow::Borrow<MailMessage>>::borrow);
    let mut entries = Vec::with_capacity(messages.len());
    let mut display_index = 0;
    if !group_by_date {
        push_flat(&mut entries, &mut display_index, messages.collect());
        return entries;
    }

    // Keep source order within each section. A late sync can briefly deliver
    // rows out of date order, so gather by section and sort the sections by
    // the message nearest the list's start before flattening. Only the recent
    // sections are accordions. Older and undated mail stays visible as one
    // flat run, regardless of collapse state.
    let starts = section_starts(now, first_weekday);
    let mut sections = starts.map(|_| None::<(DateGroup, i64, Vec<&MailMessage>)>);
    let mut older_rows = Vec::new();
    for message in messages {
        let Some(section) = starts.iter().position(|start| message.date_ms >= *start) else {
            older_rows.push(message);
            continue;
        };
        let (_, first, group_rows) = sections[section].get_or_insert_with(|| {
            let group = date_group(message.date_ms, now, first_weekday);
            (group, message.date_ms, Vec::new())
        });
        *first = match order {
            ListOrder::NewestFirst => (*first).max(message.date_ms),
            ListOrder::OldestFirst => (*first).min(message.date_ms),
        };
        group_rows.push(message);
    }
    let mut ordered = sections.into_iter().flatten().collect::<Vec<_>>();
    match order {
        ListOrder::NewestFirst => ordered.sort_by_key(|(_, first, _)| std::cmp::Reverse(*first)),
        ListOrder::OldestFirst => ordered.sort_by_key(|(_, first, _)| *first),
    }

    entries.reserve(ordered.len());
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
        let group_key = SharedString::from(group.key);
        entries.push(ListRow::Header(Box::new(MailListEntry {
            is_header: true,
            group_key: group_key.clone(),
            group_kind: group.kind.into(),
            group_count: i32::try_from(group_rows.len()).unwrap_or(i32::MAX),
            expanded: !collapsed,
            parted: false,
            email_index: -1,
            email: EmailRow::default(),
        })));
        if collapsed {
            display_index += group_rows.len();
            continue;
        }
        for message in group_rows {
            entries.push(message_row(message, display_index, &group_key));
            display_index += 1;
        }
    }
    push_flat(&mut entries, &mut display_index, older_rows);
    entries
}

/// Rows without a section, which stay shown whatever is collapsed.
fn push_flat(entries: &mut Vec<ListRow>, display_index: &mut usize, rows: Vec<&MailMessage>) {
    for message in rows {
        entries.push(message_row(message, *display_index, &SharedString::new()));
        *display_index += 1;
    }
}

/// Starts a list opened further down, offering the rows before. It is a
/// header, which keyboard navigation passes over.
pub(super) fn earlier_entry() -> ListRow {
    ListRow::Header(Box::new(MailListEntry {
        is_header: true,
        group_key: "earlier".into(),
        group_kind: "earlier".into(),
        group_count: 0,
        expanded: false,
        parted: false,
        email_index: -1,
        email: EmailRow::default(),
    }))
}

/// Ends a list whose older unread mail is only on the server, or starts one
/// shown oldest first, saying how much. It is a header, which keyboard
/// navigation passes over.
pub(super) fn server_only_entry(count: u32) -> ListRow {
    ListRow::Header(Box::new(MailListEntry {
        is_header: true,
        group_key: "server-only".into(),
        group_kind: "server-only".into(),
        group_count: i32::try_from(count).unwrap_or(i32::MAX),
        expanded: false,
        parted: false,
        email_index: -1,
        email: EmailRow::default(),
    }))
}

/// Ends a list of search results whose rows are all here: the search of the
/// servers past them. It is a header, which keyboard navigation passes over.
pub(super) fn server_search_entry() -> ListRow {
    ListRow::Header(Box::new(MailListEntry {
        is_header: true,
        group_key: "server-search".into(),
        group_kind: "server-search".into(),
        group_count: 0,
        expanded: false,
        parted: false,
        email_index: -1,
        email: EmailRow::default(),
    }))
}

fn message_row(message: &MailMessage, index: usize, group_key: &SharedString) -> ListRow {
    ListRow::Message {
        message: message.clone(),
        group_key: group_key.clone(),
        index: i32::try_from(index).unwrap_or(i32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mail_list_model::MailListModel;
    use slint::Model;

    fn project_mail_list(
        messages: &[MailMessage],
        groups: &MailGroupState,
        group_by_date: bool,
        order: ListOrder,
        now: DateTime<Local>,
        first_weekday: Weekday,
    ) -> Vec<MailListEntry> {
        let rows =
            super::project_mail_list(messages, groups, group_by_date, order, now, first_weekday);
        let model = MailListModel::default();
        model.show(rows, Default::default());
        model.iter().collect()
    }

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
    fn the_sections_start_where_their_messages_do() {
        let kinds = ["today", "yesterday", "this-week", "last-week", "this-month"];
        // A Monday that is the first of its month, a day in the middle of
        // one, a year's first days, and the days the clocks change here.
        for (year, month, day) in [
            (2026, 6, 1),
            (2026, 9, 30),
            (2026, 1, 1),
            (2026, 1, 5),
            (2026, 3, 29),
            (2026, 10, 25),
        ] {
            let now = local_day(year, month, day);
            for first_weekday in [Weekday::Mon, Weekday::Sun, Weekday::Sat] {
                let starts = section_starts(now, first_weekday);
                for hours in -24..24 * 45 {
                    let time = (now - Duration::hours(hours)).timestamp_millis();
                    let section = starts.iter().position(|start| time >= *start);
                    let kind = date_group(time, now, first_weekday).kind;
                    assert_eq!(
                        section.map(|section| kinds[section]),
                        kinds.contains(&kind).then_some(kind),
                        "{hours} hours before {now}, weeks from {first_weekday}"
                    );
                }
            }
        }
    }

    /// Two hours behind UTC, one from the clock change of 2026-03-29 at
    /// midnight on.
    #[derive(Clone, Copy, Debug)]
    struct NoMidnight;
    impl TimeZone for NoMidnight {
        type Offset = chrono::FixedOffset;

        fn from_offset(_: &Self::Offset) -> Self {
            Self
        }
        fn offset_from_local_date(&self, _: &NaiveDate) -> chrono::LocalResult<Self::Offset> {
            unreachable!()
        }
        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<Self::Offset> {
            let change = NaiveDate::from_ymd_opt(2026, 3, 29)
                .unwrap()
                .and_time(NaiveTime::MIN);
            let hours = if *local < change {
                2
            } else if *local < change + Duration::hours(1) {
                return chrono::LocalResult::None;
            } else {
                1
            };
            chrono::LocalResult::Single(chrono::FixedOffset::west_opt(hours * 3600).unwrap())
        }
        fn offset_from_utc_date(&self, _: &NaiveDate) -> Self::Offset {
            unreachable!()
        }
        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> Self::Offset {
            let change = NaiveDate::from_ymd_opt(2026, 3, 29)
                .unwrap()
                .and_hms_opt(2, 0, 0)
                .unwrap();
            let hours = if *utc < change { 2 } else { 1 };
            chrono::FixedOffset::west_opt(hours * 3600).unwrap()
        }
    }

    #[test]
    fn a_day_without_a_midnight_starts_when_the_clocks_have_changed() {
        let start = |day| {
            let day = NaiveDate::from_ymd_opt(2026, 3, day).unwrap();
            DateTime::<Utc>::from_timestamp_millis(day_start(&NoMidnight, day))
                .unwrap()
                .to_rfc3339()
        };
        assert_eq!(start(28), "2026-03-28T02:00:00+00:00");
        assert_eq!(start(29), "2026-03-29T02:00:00+00:00");
        assert_eq!(start(30), "2026-03-30T01:00:00+00:00");
    }

    #[test]
    fn collapsed_sections_keep_headers_and_other_messages_in_order() {
        let now = local_day(2026, 1, 5);
        let mut messages = crate::mail::fixture_messages();
        messages.truncate(3);
        messages[0].date_ms = now.timestamp_millis();
        messages[1].date_ms = now.timestamp_millis();
        messages[2].date_ms = local_day(2025, 12, 30).timestamp_millis();
        let today_key = mail_group_key(messages[0].date_ms, now, Weekday::Mon);
        let mut groups = MailGroupState::default();

        let expanded = project_mail_list(
            &messages,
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
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(reopened.len(), expanded.len());
        let shown = |entries: &[MailListEntry]| {
            entries
                .iter()
                .map(|entry| (entry.email.id, entry.email_index, entry.expanded))
                .collect::<Vec<_>>()
        };
        assert_eq!(shown(&reopened), shown(&expanded));

        groups.toggle(&today_key);
        groups.reveal(&today_key);
        let revealed = project_mail_list(
            &messages,
            &groups,
            true,
            ListOrder::NewestFirst,
            now,
            Weekday::Mon,
        );
        assert_eq!(revealed.len(), 5);
        assert!(revealed[0].expanded);

        let reordered_messages = vec![
            messages[2].clone(),
            messages[0].clone(),
            messages[1].clone(),
        ];
        let reordered = project_mail_list(
            &reordered_messages,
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
        let entries = project_mail_list(
            &messages,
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
        let entries = project_mail_list(
            &messages,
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
        let entries = project_mail_list(
            &messages,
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
}
