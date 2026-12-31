//! What the system's own menus and alerts say in the Apple look
//! (src/look/apple/menus.rs, src/look/apple/alerts.rs), and in what order.
use slint::{Color, ModelRc, VecModel};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { MenuPlace, MenuRequest, PopupMenuEntry } from "../ui/components/menu-entry.slint";
    export { AlertRequest } from "../ui/components/alert-request.slint";
    export { AccountRow } from "../ui/models.slint";
    export component Nothing inherits Window { }
}

#[path = "../src/look/apple/alerts/content.rs"]
#[allow(dead_code)]
mod alerts;
#[path = "../src/look/apple/menus/content.rs"]
mod menus;

/// Shows which titles are written as a menu's. How they are is tested in
/// src/menu_titles.rs.
mod menu_titles {
    pub(crate) fn title(text: &str) -> String {
        text.to_uppercase()
    }
}

/// Shows which titles are written as someone's name and address. How they are
/// is tested in src/direction.rs.
mod direction {
    pub(crate) fn person_label(person: &str) -> slint::SharedString {
        slint::format!("[{person}]")
    }
}

use alerts::{ALTERNATIVE, CONFIRM};
use menus::{Choice, Does, Page, pages, title};

fn list<T: Clone + 'static>(items: impl IntoIterator<Item = T>) -> ModelRc<T> {
    ModelRc::new(items.into_iter().collect::<VecModel<_>>())
}

fn entry(id: &str, title: &str, group: i32) -> PopupMenuEntry {
    PopupMenuEntry {
        id: id.into(),
        title: title.into(),
        group,
        ..PopupMenuEntry::default()
    }
}

/// What a page shows, a line for each entry and an empty one between groups,
/// with the pages it opens further in and a mark on what is checked.
fn lines(page: &Page) -> Vec<String> {
    let mut lines = Vec::new();
    for (number, group) in page.iter().enumerate() {
        if number > 0 {
            lines.push(String::new());
        }
        for item in group {
            let checked = item.entry.checkable && item.entry.checked;
            lines.push(title(&item.entry) + if checked { " ✓" } else { "" });
            if let Does::Open(page) = &item.does {
                let further = self::lines(page).into_iter();
                lines.extend(further.map(|line| format!("  {line}")));
            }
        }
    }
    lines
}

/// The title of each entry that can be chosen, with what the window hears then.
fn heard(page: &Page, choices: &[Choice]) -> Vec<(String, String, i32)> {
    let items = page.iter().flatten();
    items
        .flat_map(|item| match &item.does {
            Does::Choose(choice) => {
                let Choice { id, index } = &choices[*choice];
                vec![(title(&item.entry), id.to_string(), *index)]
            }
            Does::Open(page) => heard(page, choices),
        })
        .collect()
}

fn shown(request: &MenuRequest) -> Vec<String> {
    lines(&pages(request).0)
}

#[test]
fn an_entry_from_a_model_can_be_on_a_page_of_its_own() {
    let request = MenuRequest {
        model: list([
            entry("unread", "Unread", 0),
            PopupMenuEntry {
                submenu: "columns".into(),
                ..entry("", "Columns", 1)
            },
            PopupMenuEntry {
                parent: "columns".into(),
                ..entry("size", "Size", 0)
            },
        ]),
        ..MenuRequest::default()
    };

    let (page, choices) = pages(&request);

    assert_eq!(lines(&page), ["UNREAD", "", "COLUMNS", "  SIZE"]);
    assert!(heard(&page, &choices).contains(&("SIZE".into(), "size".into(), 2)));
}

#[test]
fn a_menu_has_its_lists_in_order_and_its_pages_inside() {
    let request = MenuRequest {
        entries: list([
            entry("reply", "Reply to sender", 0),
            PopupMenuEntry {
                hidden: true,
                ..entry("gone", "Gone", 0)
            },
            PopupMenuEntry {
                submenu: "labels".into(),
                ..entry("", "Label as", 1)
            },
        ]),
        model: list([PopupMenuEntry {
            dot: Color::from_rgb_u8(255, 0, 0),
            ..entry("7", "to do", 0)
        }]),
        model_page: "labels".into(),
        model_titles: list(["later on".into()]),
        model_titles_page: "labels".into(),
        trailing: list([entry("delete", "Delete", 2)]),
        ..MenuRequest::default()
    };

    let (page, choices) = pages(&request);

    // Names of the user's own stay as they are.
    assert_eq!(
        lines(&page),
        [
            "REPLY TO SENDER",
            "",
            "LABEL AS",
            "  to do",
            "  later on",
            "",
            "DELETE"
        ]
    );
    let entry = |title: &str, id: &str, index| (title.to_owned(), id.to_owned(), index);
    assert_eq!(
        heard(&page, &choices),
        [
            entry("REPLY TO SENDER", "reply", -1),
            entry("to do", "7", 0),
            entry("later on", "", 1),
            entry("DELETE", "delete", -1)
        ]
    );
}

#[test]
fn a_right_click_leaves_out_what_cannot_be_chosen() {
    let disabled = |entry: PopupMenuEntry| PopupMenuEntry {
        disabled: true,
        ..entry
    };
    let entries = [
        entry("open", "Open", 0),
        disabled(entry("archive", "Archive", 0)),
        disabled(entry("copy", "Copy", 1)),
        disabled(entry("", "No links here", 2)),
    ];
    let request = |place| MenuRequest {
        entries: list(entries.clone()),
        place,
        ..MenuRequest::default()
    };

    assert_eq!(
        shown(&request(MenuPlace::At)),
        ["OPEN", "", "COPY", "", "No links here"]
    );
    assert_eq!(
        shown(&request(MenuPlace::Below)),
        ["OPEN", "ARCHIVE", "", "COPY", "", "No links here"]
    );
}

#[test]
fn a_select_checks_its_current_title() {
    let request = MenuRequest {
        model_titles: list(["small".into(), "medium".into(), "large".into()]),
        current: 1,
        place: MenuPlace::Over,
        ..MenuRequest::default()
    };

    assert_eq!(shown(&request), ["small", "medium ✓", "large"]);
}

fn account(id: i32, name: &str, email: &str) -> AccountRow {
    AccountRow {
        id,
        name: name.into(),
        email: email.into(),
        ..AccountRow::default()
    }
}

#[test]
fn a_senders_accounts_come_before_its_addresses() {
    let request = MenuRequest {
        accounts: list([
            account(7, "Alex Rivera", "alex@flectar.com"),
            account(9, "support@flectar.com", "support@flectar.com"),
        ]),
        account: 9,
        model_titles: list(
            ["Support <support@flectar.com>", "Help <help@flectar.com>"].map(Into::into),
        ),
        current: 1,
        trailing: list([entry("more", "Another address", 0)]),
        place: MenuPlace::Over,
        ..MenuRequest::default()
    };

    let (page, choices) = pages(&request);

    assert_eq!(
        lines(&page),
        [
            "[Alex Rivera  <alex@flectar.com>]",
            "[support@flectar.com] ✓",
            "",
            "Support <support@flectar.com>",
            "Help <help@flectar.com> ✓",
            "ANOTHER ADDRESS"
        ]
    );
    let numbers: Vec<i32> = choices.iter().map(|choice| choice.index).collect();
    assert_eq!(numbers, [0, 1, 2, 3, -1]);
}

#[test]
fn the_only_account_makes_way_for_its_addresses() {
    let request = MenuRequest {
        accounts: list([account(7, "Alex Rivera", "alex@flectar.com")]),
        account: 7,
        model_titles: list(
            ["Alex Rivera <alex@flectar.com>", "Help <help@flectar.com>"].map(Into::into),
        ),
        place: MenuPlace::Over,
        ..MenuRequest::default()
    };

    let (page, choices) = pages(&request);

    assert_eq!(
        lines(&page),
        [
            "Alex Rivera <alex@flectar.com> ✓",
            "Help <help@flectar.com>"
        ]
    );
    let numbers: Vec<i32> = choices.iter().map(|choice| choice.index).collect();
    assert_eq!(numbers, [1, 2], "the account still counts");

    // One with a single address has nothing else to show.
    let request = MenuRequest {
        model_titles: list([]),
        ..request
    };
    assert_eq!(shown(&request), ["[Alex Rivera  <alex@flectar.com>] ✓"]);
}

#[test]
fn a_word_of_the_apps_can_stand_for_the_first_title() {
    let request = MenuRequest {
        model_titles: list(["none".into(), "Work".into()]),
        first_title: "No signature".into(),
        place: MenuPlace::Over,
        ..MenuRequest::default()
    };

    assert_eq!(shown(&request), ["No signature ✓", "Work"]);
}

#[test]
fn a_page_that_opens_itself_ends() {
    let again = PopupMenuEntry {
        submenu: "again".into(),
        ..entry("", "Again", 0)
    };
    let request = MenuRequest {
        entries: list([
            again.clone(),
            PopupMenuEntry {
                parent: "again".into(),
                ..again
            },
        ]),
        ..MenuRequest::default()
    };

    assert_eq!(shown(&request).len(), 4);
}

/// The answers of an alert from the most prominent on, with the one that
/// Return gives marked, and the ones that destroy something.
fn answers(request: &AlertRequest) -> Vec<(i32, &str)> {
    let answers = alerts::buttons(request).into_iter();
    answers
        .map(|button| {
            let say = match (button.preferred, button.destructive) {
                (true, false) => "return",
                (false, true) => "destroys",
                (false, false) => "",
                (true, true) => panic!("Return destroys something"),
            };
            (button.answer, say)
        })
        .collect()
}

#[test]
fn return_gives_the_first_answer_only_where_nothing_is_lost() {
    let ask = AlertRequest {
        title: "Go on?".into(),
        confirm_label: "Go on".into(),
        cancel_label: "Cancel".into(),
        ..AlertRequest::default()
    };
    let three = AlertRequest {
        alternative_label: "Another way".into(),
        ..ask.clone()
    };

    assert_eq!(answers(&ask), [(CONFIRM, "return")]);
    let destroys = AlertRequest {
        destructive: true,
        ..ask.clone()
    };
    assert_eq!(answers(&destroys), [(CONFIRM, "destroys")]);
    let asks_for_care = AlertRequest {
        safe_default: true,
        ..ask
    };
    assert_eq!(answers(&asks_for_care), [(CONFIRM, "")]);

    assert_eq!(answers(&three), [(CONFIRM, "return"), (ALTERNATIVE, "")]);
    let safe_way_on = AlertRequest {
        alternative_first: true,
        destructive: true,
        ..three
    };
    assert_eq!(
        answers(&safe_way_on),
        [(ALTERNATIVE, "return"), (CONFIRM, "destroys")]
    );
}

#[test]
fn an_alert_says_each_part_of_a_question_in_a_paragraph() {
    let request = AlertRequest {
        subject: "ana@example.com".into(),
        detail: "It can't be undone.".into(),
        ..AlertRequest::default()
    };

    assert_eq!(
        alerts::message(&request),
        "ana@example.com\n\nIt can't be undone."
    );
}
