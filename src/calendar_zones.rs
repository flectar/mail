//! The time zones the event editor offers, as it lists and finds them.

use crate::SearchChoice;
use flectar_mail_core::calendar::event_zones::{device, folded, offered, offset_minutes};

/// The place a zone is named for, as people write it.
pub(crate) fn place(zone: &str) -> String {
    zone.strip_prefix("Etc/").unwrap_or(zone).replace('_', " ")
}

/// The place with how far its clocks are from UTC at `ms`.
pub(crate) fn label(zone: &str, ms: i64) -> String {
    let place = place(zone);
    match offset_minutes(zone, ms) {
        Some(minutes) if place != "UTC" => {
            let sign = if minutes < 0 { '-' } else { '+' };
            let (hours, minutes) = (minutes.abs() / 60, minutes.abs() % 60);
            format!("{place} · UTC{sign}{hours:02}:{minutes:02}")
        }
        _ => place,
    }
}

/// What choosing the picker's choice `index` sets: this device's zone, which
/// is the first and has no name, or one of those offered.
pub(crate) fn chosen(index: i32, outlook: bool) -> Option<&'static str> {
    match usize::try_from(index).ok()? {
        0 => Some(""),
        index => offered(outlook).nth(index - 1),
    }
}

/// The choices that have every word of `query`, those that start one of
/// their own with it first. `here` is what this device's zone is called.
pub(crate) fn matching(query: &str, here: &str, outlook: bool, ms: i64) -> Vec<SearchChoice> {
    let query = folded(query);
    let words = query.split_whitespace().collect::<Vec<_>>();
    let device = format!("{here} {}", device().unwrap_or_default());
    let mut found = std::iter::once(folded(&device))
        .chain(offered(outlook).map(folded))
        .enumerate()
        .filter_map(|(index, name)| {
            let starts = words
                .first()
                .is_none_or(|word| name.split_whitespace().any(|part| part.starts_with(word)));
            words
                .iter()
                .all(|word| name.contains(word))
                .then_some((!starts, index))
        })
        .collect::<Vec<_>>();
    found.sort_unstable();
    found
        .into_iter()
        .filter_map(|(_, index)| {
            let index = i32::try_from(index).ok()?;
            let label = match chosen(index, outlook)? {
                "" => here.into(),
                zone => label(zone, ms).into(),
            };
            Some(SearchChoice { index, label })
        })
        .collect()
}

/// The row of `zone` among `rows`, or -1.
pub(crate) fn row_of(rows: &[SearchChoice], zone: &str, outlook: bool) -> i32 {
    rows.iter()
        .position(|row| chosen(row.index, outlook) == Some(zone))
        .and_then(|row| i32::try_from(row).ok())
        .unwrap_or(-1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: &str = "This device's time zone";
    /// 2026-12-10T12:00:00Z
    const DECEMBER: i64 = 1_796_904_000_000;
    /// 2026-07-10T12:00:00Z
    const JULY: i64 = 1_783_684_800_000;

    fn labels(query: &str, outlook: bool) -> Vec<String> {
        matching(query, HERE, outlook, DECEMBER)
            .into_iter()
            .map(|row| row.label.into())
            .collect()
    }

    #[test]
    fn a_zone_says_how_far_its_clocks_are_from_utc_on_that_day() {
        assert_eq!(
            label("America/New_York", DECEMBER),
            "America/New York · UTC-05:00"
        );
        assert_eq!(
            label("America/New_York", JULY),
            "America/New York · UTC-04:00"
        );
        assert_eq!(label("Asia/Kolkata", JULY), "Asia/Kolkata · UTC+05:30");
        assert_eq!(label("Etc/UTC", JULY), "UTC");
        assert_eq!(label("Nowhere/At_All", JULY), "Nowhere/At All");
    }

    #[test]
    fn zones_are_found_by_a_part_with_a_space_and_without_accents() {
        for query in ["new york", "New_York", "york", "america/new york", "NEW Y"] {
            assert!(
                labels(query, false).contains(&"America/New York · UTC-05:00".to_owned()),
                "{query}"
            );
        }
        assert_eq!(
            labels("são paulo", false),
            ["America/Sao Paulo · UTC-03:00"]
        );
        // A place that starts with what was typed goes before one that has it.
        let rome = labels("rom", false);
        assert_eq!(rome[0], "Europe/Rome · UTC+01:00");
        assert!(labels("no such place", false).is_empty());
    }

    #[test]
    fn a_choice_gives_back_its_zone() {
        for outlook in [false, true] {
            let rows = matching("", HERE, outlook, DECEMBER);
            assert_eq!(rows[0].label, HERE);
            assert_eq!(row_of(&rows, "", outlook), 0);
            for zone in ["Etc/UTC", "Asia/Tokyo"] {
                let row = usize::try_from(row_of(&rows, zone, outlook)).unwrap();
                assert_eq!(rows[row].label, label(zone, DECEMBER));
                assert_eq!(chosen(rows[row].index, outlook), Some(zone));
            }
        }
        let found = matching("tokyo", HERE, false, DECEMBER);
        assert_eq!(chosen(found[0].index, false), Some("Asia/Tokyo"));
        assert_eq!(chosen(-1, false), None);
        assert_eq!(chosen(100_000, false), None);
    }
}
