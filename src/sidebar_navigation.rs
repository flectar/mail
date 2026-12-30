//! Where the keyboard goes among the rows of the mail sidebar (#1902),
//! independent of widgets.

use crate::{MailboxRole, SidebarRow, SidebarRowKind, SidebarTarget};
use slint::{Model, ModelExt, ModelRc, SharedString};

/// How deep each row is, from the accounts and sections at 0. A label over a
/// group of rows is none that the keyboard stops at.
fn depths(rows: &[SidebarRow]) -> Vec<Option<i32>> {
    use SidebarRowKind as Kind;
    // The rows below a More row that belong in it are one deeper: an account's
    // last labels, or the built-in mailboxes, which its folders come after.
    let mut in_more = false;
    rows.iter()
        .map(|row| {
            let depth = match row.kind {
                Kind::UnifiedHeading | Kind::AccountsHeading => None,
                Kind::FavoritesSection
                | Kind::UnifiedSection
                | Kind::CategoriesSection
                | Kind::GlobalLabelsSection
                | Kind::SavedSearchesSection
                | Kind::ProfileFoldersSection
                | Kind::Account => Some(0),
                Kind::Folder | Kind::ProfileFolder => Some(1 + row.mailbox.depth),
                Kind::AccountLabel => Some(2 + row.label.depth),
                Kind::AccountLabelsMore | Kind::NewLabel => Some(2),
                _ => Some(1),
            };
            let more = matches!(row.kind, Kind::MailboxesMore | Kind::AccountLabelsMore);
            in_more &= match row.kind {
                Kind::AccountLabel => true,
                Kind::Folder | Kind::UnifiedMailbox | Kind::Snoozed | Kind::Scheduled => {
                    row.mailbox.depth > 0 || row.view.role != MailboxRole::None
                }
                _ => false,
            };
            let depth = depth.map(|depth| depth + i32::from(in_more));
            in_more |= more;
            depth
        })
        .collect()
}

/// Whether the row shows the rows below it, for one that can hide them.
fn open(row: &SidebarRow) -> Option<bool> {
    use SidebarRowKind as Kind;
    match row.kind {
        Kind::FavoritesSection
        | Kind::UnifiedSection
        | Kind::CategoriesSection
        | Kind::GlobalLabelsSection
        | Kind::SavedSearchesSection
        | Kind::ProfileFoldersSection
        | Kind::Account
        | Kind::AccountLabelsSection
        | Kind::AccountLabelsMore
        | Kind::MailboxesMore => Some(row.open),
        Kind::Folder | Kind::ProfileFolder => {
            row.mailbox.has_children.then_some(row.mailbox.expanded)
        }
        Kind::AccountLabel => row.label.has_children.then_some(row.label.expanded),
        _ => None,
    }
}

/// The mailbox the row opens, as its click does. A folder that holds only
/// folders opens none, and a saved search has an id instead.
fn scope(row: &SidebarRow) -> SharedString {
    use SidebarRowKind as Kind;
    match row.kind {
        Kind::UnifiedInbox => "Unified Inbox".into(),
        Kind::UnifiedMailbox => row.mailbox.scope.clone(),
        Kind::ProfileFolder if row.mailbox.is_selectable => row.mailbox.scope.clone(),
        Kind::Folder | Kind::Favorite
            if row.mailbox.is_selectable || row.mailbox.role != MailboxRole::None =>
        {
            row.mailbox.scope.clone()
        }
        Kind::Snoozed => "Snoozed".into(),
        Kind::Scheduled => "Scheduled".into(),
        Kind::Important => "Important".into(),
        Kind::Other => "Other".into(),
        Kind::Category => slint::format!("Category:{}", row.label.id),
        Kind::GlobalLabel => slint::format!("GlobalLabel:{}", row.label.id),
        Kind::AccountLabel | Kind::FavoriteLabel => {
            slint::format!("AccountLabel:{}", row.label.id)
        }
        _ => SharedString::default(),
    }
}

/// The place of the row with this key, or -1. A binding that asks for it asks
/// again when the rows change.
pub(super) fn index(rows: ModelRc<SidebarRow>, key: SharedString) -> i32 {
    rows.model_tracker().track_row_count_changes();
    (0..rows.row_count())
        .find(|index| {
            rows.row_data_tracked(*index)
                .is_some_and(|row| row.key == key && row.show_row)
        })
        .map_or(-1, |index| index as i32)
}

/// Whether the row opens a mailbox or a saved search.
fn opens(row: &SidebarRow) -> bool {
    row.kind == SidebarRowKind::SavedSearch || !scope(row).is_empty()
}

/// Where the rows are that the one at `index` is in, the closest first. The
/// label over a group ends the search, as the rows below it are in nothing.
fn around(depths: &[Option<i32>], index: usize) -> impl Iterator<Item = usize> {
    let mut inner = depths[index];
    (0..index)
        .rev()
        .map_while(|index| depths[index].map(|depth| (index, depth)))
        .filter(move |(_, depth)| {
            let around = Some(*depth) < inner;
            if around {
                inner = Some(*depth);
            }
            around
        })
        .map(|(index, _)| index)
}

/// The row `movement` leads to. It starts at the row with the key `current`,
/// or at the open mailbox when that one is gone. "open" prefers the open
/// mailbox, and "current" stays. Without either row, all lead to the first,
/// but "last". Above the first row there is none. "found" leads to the first
/// row that opens a mailbox, past the account it is in.
///
/// "next" and "previous" go `step` rows on, as far as there are rows. Only a
/// single step leads above the first.
///
/// "lost" is for a cursor whose row is gone, with the keys of the rows that it
/// was in, one a line. It leads to the one that was closed around it, or else
/// to the open mailbox.
///
/// "opened" leads to the open mailbox alone, if it has a row.
///
/// "in" opens a row, or goes to the first one in it, and "out" closes it, or
/// goes to the one it is in, as in other trees.
pub(super) fn target(
    rows: ModelRc<SidebarRow>,
    current: SharedString,
    movement: SharedString,
    step: i32,
    selected_scope: SharedString,
    selected_search: i32,
) -> SidebarTarget {
    let none = SidebarTarget {
        index: -1,
        ..Default::default()
    };
    // A binding asks again when the rows change.
    rows.model_tracker().track_row_count_changes();
    let all = (0..rows.row_count())
        .filter_map(|index| rows.row_data_tracked(index))
        .collect::<Vec<_>>();
    let depths = depths(&all);
    // A row that is closing is on its way out.
    let stops = (0..all.len())
        .filter(|index| all[*index].show_row && depths[*index].is_some())
        .collect::<Vec<_>>();
    if stops.is_empty() {
        return none;
    }
    let selected = |row: &SidebarRow| {
        if selected_search >= 0 {
            row.kind == SidebarRowKind::SavedSearch && row.label.id == selected_search
        } else {
            !selected_scope.is_empty() && scope(row) == selected_scope
        }
    };
    let here = stops.iter().position(|index| all[*index].key == current);
    let open_row = || stops.iter().position(|index| selected(&all[*index]));
    // The closest row that was closed around a lost cursor.
    let closed = (movement == "lost").then(|| {
        current.split('\n').find_map(|key| {
            let closed = |row: &SidebarRow| row.key == key && open(row) == Some(false);
            stops.iter().position(|index| closed(&all[*index]))
        })
    });
    let closed = closed.flatten();
    let start = match movement.as_str() {
        "lost" => closed.or_else(open_row),
        "opened" => match open_row() {
            Some(stop) => Some(stop),
            None => return none,
        },
        // A favorite and its folder are both the open mailbox.
        "open" => here
            .filter(|stop| selected(&all[stops[*stop]]))
            .or_else(open_row)
            .or(here),
        _ => here.or_else(open_row),
    };
    let step = usize::try_from(step).unwrap_or(1);
    let mut turns = false;
    let stop = match (movement.as_str(), start) {
        ("last", _) => stops.len() - 1,
        ("found", _) => stops
            .iter()
            .position(|index| opens(&all[*index]))
            .unwrap_or(0),
        ("first", _) | (_, None) => 0,
        ("next", Some(stop)) => (stop + step).min(stops.len() - 1),
        ("previous", Some(0)) if step == 1 => return none,
        ("previous", Some(stop)) => stop.saturating_sub(step),
        ("in", Some(stop)) => match open(&all[stops[stop]]) {
            Some(false) => {
                turns = true;
                stop
            }
            Some(true) => stops
                .get(stop + 1)
                .filter(|next| depths[**next] > depths[stops[stop]])
                .map_or(stop, |_| stop + 1),
            None => stop,
        },
        ("out", Some(stop)) => {
            if open(&all[stops[stop]]) == Some(true) {
                turns = true;
                stop
            } else {
                around(&depths, stops[stop])
                    .find_map(|index| stops.iter().position(|stop| *stop == index))
                    .unwrap_or(stop)
            }
        }
        (_, Some(stop)) => stop,
    };
    let row = &all[stops[stop]];
    let open = open(row);
    SidebarTarget {
        key: row.key.clone(),
        index: stops[stop] as i32,
        within: around(&depths, stops[stop])
            .map(|index| all[index].key.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .into(),
        scope: scope(row),
        turns: turns || movement == "current" && open.is_some() || closed.is_some(),
        open: open.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MailLabelRow, MailboxRow};
    use SidebarRowKind as Kind;

    fn row(kind: Kind, key: &str) -> SidebarRow {
        SidebarRow {
            key: key.into(),
            kind,
            show_row: true,
            open: true,
            ..Default::default()
        }
    }

    fn step(rows: &[SidebarRow], from: &str, movement: &str) -> SidebarTarget {
        let rows = ModelRc::new(slint::VecModel::from(rows.to_vec()));
        target(
            rows,
            from.into(),
            movement.into(),
            1,
            "AccountLabel:3".into(),
            -1,
        )
    }

    fn label(id: i32, depth: i32) -> SidebarRow {
        SidebarRow {
            label: MailLabelRow {
                id,
                depth,
                ..Default::default()
            },
            ..row(Kind::AccountLabel, &format!("label:{id}"))
        }
    }

    #[test]
    fn left_goes_to_the_row_a_label_is_in_and_no_further_than_its_group() {
        let rows = [
            row(Kind::UnifiedSection, "section"),
            row(Kind::AccountsHeading, "accounts"),
            row(Kind::Snoozed, "snoozed"),
            row(Kind::Account, "account"),
            row(Kind::AccountLabelsSection, "labels"),
            label(1, 0),
            label(2, 1),
            label(3, 1),
        ];
        let mut rows = rows.to_vec();
        for (from, to) in [
            ("label:3", "label:1"),
            ("label:1", "labels"),
            ("snoozed", "snoozed"),
        ] {
            assert_eq!(step(&rows, from, "out").key, to, "from {from}");
        }
        assert!(step(&rows, "labels", "out").turns);
        rows[4].open = false;
        assert_eq!(step(&rows, "labels", "out").key, "account");
        assert!(step(&rows, "labels", "in").turns);
        // A row on its way out is passed by, also as the start.
        rows[6].show_row = false;
        assert_eq!(step(&rows, "label:1", "next").key, "label:3");
        assert_eq!(step(&rows, "label:2", "current").key, "label:3");
        assert_eq!(step(&rows, "section", "previous").index, -1);
        assert_eq!(step(&[], "", "next").index, -1);
    }

    #[test]
    fn what_more_shows_is_in_it_and_the_folders_after_it_are_not() {
        let mailbox = |key: &str, depth, role| {
            let mut row = row(Kind::Folder, key);
            row.mailbox.depth = depth;
            row.view.role = role;
            row
        };
        let rows = [
            row(Kind::Account, "account"),
            mailbox("sent", 0, MailboxRole::Sent),
            row(Kind::MailboxesMore, "more"),
            mailbox("spam", 0, MailboxRole::Spam),
            mailbox("in spam", 1, MailboxRole::None),
            mailbox("garden", 0, MailboxRole::None),
            row(Kind::AccountLabelsSection, "labels"),
            row(Kind::AccountLabelsMore, "more labels"),
            label(1, 0),
            row(Kind::NewLabel, "new label"),
        ];
        assert_eq!(step(&rows, "more", "in").key, "spam");
        for (from, to) in [
            ("in spam", "spam"),
            ("spam", "more"),
            ("garden", "account"),
            ("label:1", "more labels"),
            ("new label", "labels"),
        ] {
            assert_eq!(step(&rows, from, "out").key, to, "from {from}");
        }
    }

    #[test]
    fn a_cursor_goes_to_the_row_that_was_closed_around_it() {
        let mut rows = vec![
            row(Kind::Account, "account"),
            row(Kind::AccountLabelsSection, "labels"),
            label(1, 0),
            label(2, 1),
            row(Kind::Account, "other"),
            label(3, 0),
        ];
        let within = step(&rows, "label:2", "current").within;
        assert_eq!(within, "label:1\nlabels\naccount");
        // The account folds with all that is in it. Its other rows are open.
        rows[0].open = false;
        rows.drain(1..4);
        assert_eq!(step(&rows, &within, "lost").key, "account");
        // Nothing was closed: the row itself has gone.
        rows[0].open = true;
        assert_eq!(step(&rows, &within, "lost").key, "label:3");
    }

    #[test]
    fn what_was_found_is_the_first_mailbox_and_not_its_account() {
        let rows = [
            row(Kind::Account, "account"),
            row(Kind::AccountLabelsSection, "labels"),
            label(1, 0),
        ];
        assert_eq!(step(&rows, "", "found").key, "label:1");
        assert_eq!(step(&rows[..2], "", "found").key, "account");
        let search = [
            row(Kind::SavedSearchesSection, "searches"),
            row(Kind::SavedSearch, "search"),
        ];
        assert_eq!(step(&search, "", "found").key, "search");
    }

    #[test]
    fn a_folder_that_holds_only_folders_opens_no_mailbox() {
        let mut row = row(Kind::Folder, "folder");
        row.mailbox = MailboxRow {
            scope: "Folder:1".into(),
            has_children: true,
            ..Default::default()
        };
        let target = step(&[row], "folder", "current");
        assert!(target.turns && target.scope.is_empty());
    }
}
