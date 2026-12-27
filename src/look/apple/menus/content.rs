//! What a menu of the system's says, and in what order. Nothing here needs an
//! Apple system, so tests/system_menus.rs checks it on any.

use crate::direction::person_label;
use crate::menu_titles;
use crate::{AccountRow, MenuPlace, MenuRequest, PopupMenuEntry};
use slint::{Model, SharedString};

/// How deep pages go. An entry that opened its own page would go on forever.
const DEEPEST: usize = 3;

/// A page of a menu: its entries in groups, which the system keeps apart.
pub(super) type Page = Vec<Vec<Item>>;

/// An entry with what choosing it does.
pub(super) struct Item {
    pub(super) entry: PopupMenuEntry,
    pub(super) does: Does,
}

pub(super) enum Does {
    /// Closes the menu with this one of its choices.
    Choose(usize),
    /// Opens this page.
    Open(Page),
}

/// What `PopupMenu` hears of an entry that was chosen.
pub(super) struct Choice {
    pub(super) id: SharedString,
    pub(super) index: i32,
}

/// The first page of a menu, with the ones its entries open, and what can be
/// chosen in them.
pub(super) fn pages(request: &MenuRequest) -> (Page, Vec<Choice>) {
    let mut choices = Vec::new();
    let page = page(&entries(request), "", DEEPEST, &mut choices);
    (page, choices)
}

/// The menu's lists as one, as `PopupMenu` has them, with the index that it
/// hears of an entry that was chosen.
fn entries(request: &MenuRequest) -> Vec<(PopupMenuEntry, i32)> {
    let from_model = request.model.iter().map(|entry| PopupMenuEntry {
        disabled: entry.disabled || request.model_disabled,
        parent: match entry.parent.as_str() {
            "" => request.model_page.clone(),
            _ => entry.parent.clone(),
        },
        ..entry
    });
    // The only account says no more than its addresses do.
    let addresses_alone = request.accounts.row_count() == 1 && request.model_titles.row_count() > 0;
    let from_accounts = request.accounts.iter().map(|account| PopupMenuEntry {
        title: address(&account),
        checkable: true,
        checked: account.id == request.account,
        hidden: addresses_alone,
        group: -1,
        ..PopupMenuEntry::default()
    });
    let chosen = (request.place == MenuPlace::Over).then_some(request.current);
    let from_titles = (0..).zip(request.model_titles.iter());
    let from_titles = from_titles.map(|(index, title)| PopupMenuEntry {
        title: match &request.first_title {
            first if index == 0 && !first.is_empty() => first.clone(),
            _ => title,
        },
        disabled: request.model_titles_disabled,
        checkable: chosen.is_some(),
        checked: chosen == Some(index),
        parent: request.model_titles_page.clone(),
        ..PopupMenuEntry::default()
    });
    let fixed = |entry| (entry, -1);
    let entries = request.entries.iter().map(fixed);
    entries
        .chain(from_model.chain(from_accounts).chain(from_titles).zip(0..))
        .chain(request.trailing.iter().map(fixed))
        .filter(|(entry, _)| request.place != MenuPlace::At || !unavailable(entry))
        .collect()
}

/// An account as the composer's From field has it.
fn address(account: &AccountRow) -> SharedString {
    let AccountRow { name, email, .. } = account;
    if name == email {
        person_label(email)
    } else {
        person_label(&format!("{name}  <{email}>"))
    }
}

/// What can't be chosen now, but for the commands that are expected in a right
/// click's menu and for what a menu only says, as `PopupMenu` has it.
fn unavailable(entry: &PopupMenuEntry) -> bool {
    let only_says = entry.id.is_empty() && entry.submenu.is_empty();
    let expected = matches!(
        entry.id.as_str(),
        "cut" | "copy" | "copy-selection" | "paste"
    );
    entry.disabled && !only_says && !expected
}

fn page(
    entries: &[(PopupMenuEntry, i32)],
    name: &str,
    deepest: usize,
    choices: &mut Vec<Choice>,
) -> Page {
    let mut page = Page::new();
    let mut group = None;
    for (entry, index) in entries {
        if entry.hidden || entry.parent != name {
            continue;
        }
        let does = if entry.submenu.is_empty() {
            choices.push(Choice {
                id: entry.id.clone(),
                index: *index,
            });
            Does::Choose(choices.len() - 1)
        } else if deepest > 0 {
            Does::Open(self::page(entries, &entry.submenu, deepest - 1, choices))
        } else {
            Does::Open(Page::new())
        };
        let item = Item {
            entry: entry.clone(),
            does,
        };
        match page.last_mut() {
            Some(items) if group == Some(entry.group) => items.push(item),
            _ => page.push(vec![item]),
        }
        group = Some(entry.group);
    }
    page
}

/// An entry's title. Names stay as they are: the ones from a list of titles,
/// and those with a color of their own. So does what an entry without an id only
/// says.
pub(super) fn title(entry: &PopupMenuEntry) -> String {
    if has_dot(entry) || entry.id.is_empty() && entry.submenu.is_empty() {
        entry.title.to_string()
    } else {
        menu_titles::title(&entry.title)
    }
}

pub(super) fn has_dot(entry: &PopupMenuEntry) -> bool {
    entry.dot.alpha() > 0
}
