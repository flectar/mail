//! The palette in the main window, used with the keyboard as people use it.
use super::*;
use crate::reader_window_tests::{Inbox, inbox};
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::{item_tree::ItemRc, window::WindowInner};
use slint::platform::{Key, WindowEvent};
use std::{collections::BTreeMap, ops::ControlFlow};

/// The app with its inbox open: conversation 2, which is read, then 1, which
/// isn't.
fn open_app() -> Inbox {
    let inbox = inbox();
    let app = &inbox.app;
    let (runtime, core) = (&inbox.runtime, &inbox.core);
    let accounts = runtime.block_on(core.file_core().list_accounts());
    let mailboxes = runtime.block_on(core.load_mail_metadata(Scope::UNIFIED_INBOX));
    {
        let mut state = inbox.state.borrow_mut();
        state.connected_accounts = accounts.unwrap();
        state.set_mail_metadata(mailboxes.unwrap());
        app.set_emails(ModelRc::from(state.email_rows.clone()));
        app.set_mail_list_entries(ModelRc::from(state.mail_list_entries.clone()));
    }
    app.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    crate::form_focus::connect(app);
    crate::shortcuts::apply(app, &BTreeMap::new());
    app.global::<MotionSettings>().set_enabled(false);
    app.global::<LocalMailUi>().set_can_send(true);
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        ..Default::default()
    }])));
    app.set_startup_hydrated(true);
    app.set_active_view("mail".into());
    app.window().set_size(slint::PhysicalSize::new(1200, 800));
    register(app, &inbox.state);
    app.show().unwrap();
    settle(app);
    inbox
}

/// Lets what an event led to happen: its timers first, as after an event from
/// another thread, then its `changed` handlers, and the dialogs that open or
/// go.
fn settle(app: &AppWindow) {
    for _ in 0..3 {
        slint::platform::update_timers_and_animations();
        WindowInner::from_pub(app.window()).ensure_tree_instantiated();
    }
}

fn press(app: &AppWindow, key: impl Into<slint::SharedString>) {
    let text = key.into();
    let window = app.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    settle(app);
}

/// Presses the row of a command as a screen reader does, which reads its key
/// after its name. It is the last with that name, as the palette is over the
/// list and its buttons.
fn press_row(app: &AppWindow, name: &str) {
    let mut row = None;
    let root = ItemRc::new_root(WindowInner::from_pub(app.window()).component());
    root.visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if label.is_some_and(|label| label.split(',').next() == Some(name)) {
            row = Some(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    row.unwrap_or_else(|| panic!("nothing says {name}"))
        .accessible_action(&AccessibilityAction::Default);
    settle(app);
}

/// Presses the palette's key, which the window gives it before its views, and
/// tells whether the palette had a use for it.
fn palette_key(app: &AppWindow) -> bool {
    let press = Press {
        text: "P".into(),
        control: true,
        shift: true,
        ..Press::default()
    };
    let taken = key_pressed(app, &press);
    settle(app);
    taken
}

fn is_open(app: &AppWindow) -> bool {
    app.global::<CommandPaletteUi>().get_open()
}

/// The rows the palette shows: a name, and where it is.
fn listed(app: &AppWindow) -> Vec<(String, String)> {
    let rows = app.global::<CommandPaletteUi>().get_rows();
    rows.iter()
        .map(|row| (row.name.to_string(), row.detail.to_string()))
        .collect()
}

/// Opens the palette and types `text`.
fn find(app: &AppWindow, text: &str) -> Vec<(String, String)> {
    assert!(palette_key(app));
    for letter in text.chars() {
        press(app, letter);
    }
    listed(app)
}

/// What the palette finds by names alone.
fn names(found: &[(String, String)]) -> Vec<&str> {
    found.iter().map(|(name, _)| name.as_str()).collect()
}

#[test]
fn names_that_start_with_the_search_come_first() {
    let rank = |name: &str, detail: &str, query: &str| {
        super::rank(&fold(name), &fold(detail), &fold(query))
    };
    assert_eq!(rank("Reply all", "", "rep"), Some(0));
    assert_eq!(rank("Reply all", "", "reply a"), Some(0));
    assert_eq!(rank("Mark all as read…", "", "read all"), Some(1));
    assert_eq!(rank("Zażółć gęślą jaźń", "", "gesla"), Some(1));
    assert_eq!(rank("Projects/Alpha", "", "alpha"), Some(1));
    assert_eq!(rank("Inbox", "Work", "work in"), Some(2));
    assert_eq!(rank("Newsletter", "", "letter"), Some(2));
    assert_eq!(rank("Inbox", "Work", "inbox home"), None);
}

#[test]
fn the_key_opens_the_palette_and_closes_it() {
    let inbox = open_app();
    let app = &inbox.app;
    let other = Press {
        text: "p".into(),
        control: true,
        ..Press::default()
    };
    assert!(!key_pressed(app, &other));
    assert!(palette_key(app));
    assert!(is_open(app));
    // Before anything is typed it lists what can be done.
    let commands = listed(app);
    assert_eq!(commands[0].0, "Compose a new message");
    assert!(commands.iter().all(|(_, detail)| detail.is_empty()));
    assert!(palette_key(app));
    assert!(!is_open(app));

    assert_eq!(names(&find(app, "network")), ["Network", "Connect through"]);
    press(app, Key::Escape);
    assert!(!is_open(app));
    // It starts over each time.
    assert!(palette_key(app));
    assert_eq!(listed(app), commands);
    press(app, Key::Escape);

    // A question over the window is answered first.
    let question = app.global::<BlockSender>();
    question.set_stage("confirm".into());
    settle(app);
    assert!(!palette_key(app));
    assert!(!is_open(app));
    question.set_stage("".into());
    settle(app);

    // Settings records the key instead, while it waits for one.
    crate::shortcuts::set_recording(true);
    assert!(!palette_key(app));
    crate::shortcuts::set_recording(false);
    assert!(palette_key(app));
}

/// The list has the focus back by the time a command runs, so the command
/// acts on the mail it was offered for.
#[test]
fn a_command_acts_on_the_mail_under_the_cursor() {
    let inbox = open_app();
    let app = &inbox.app;
    let acted = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&acted);
    app.on_message_action_for_email(move |id, action| {
        record.borrow_mut().push((id, action.to_string()));
    });
    let cursor = || app.global::<MenuCommands>().get_cursor_row();
    for _ in 0..2 {
        press(app, Key::DownArrow);
    }
    assert_eq!(cursor(), 1);

    let found = find(app, "mark as");
    assert_eq!(found[0].0, "Mark as read");
    assert!(!names(&found).contains(&"Mark as unread"));
    press(app, Key::Return);
    assert!(!is_open(app));
    assert_eq!(*acted.borrow(), [(1, "mark_read".to_owned())]);
    assert_eq!(cursor(), 1);

    press(app, Key::UpArrow);
    assert_eq!(cursor(), 2);
    assert_eq!(find(app, "mark as")[0].0, "Mark as unread");
    press_row(app, "Mark as unread");
    assert!(!is_open(app));
    assert_eq!(acted.borrow()[1..], [(2, "mark_unread".to_owned())]);
    assert_eq!(cursor(), 2);

    // What can't be done now isn't offered, nor what shows already.
    app.set_active_view("calendar".into());
    settle(app);
    assert_eq!(find(app, "archive").len(), 1, "only the mailbox");
    press(app, Key::Escape);
    let views = find(app, "calendar");
    assert!(
        views.iter().all(|(_, detail)| !detail.is_empty()),
        "{views:?}"
    );
}

#[test]
fn every_command_has_a_title() {
    let inbox = open_app();
    let palette = inbox.app.global::<CommandPaletteUi>();
    for id in COMMANDS {
        let title = |opposite| palette.invoke_title((*id).into(), opposite);
        assert!(!title(false).is_empty(), "{id}");
        assert!(!title(true).is_empty(), "{id}");
    }
}

/// Folders, labels and accounts, in whichever part of the sidebar they are and
/// whether it is open.
#[test]
fn mailboxes_open_from_any_view() {
    let inbox = open_app();
    let app = &inbox.app;
    {
        let mut state = inbox.state.borrow_mut();
        let mut accounts = state.mailboxes.iter_mut().filter(|entry| entry.is_account);
        accounts.next().unwrap().label = "Work".into();
        let of_account = state.mailboxes.iter().find(|entry| !entry.is_account);
        let of_account = of_account.unwrap().clone();
        let folder = |folder_id, parent_folder_id, label: &str, holds_mail| MailboxEntry {
            folder_id,
            parent_folder_id,
            depth: usize::from(parent_folder_id >= 0),
            has_children: !holds_mail,
            is_standard: false,
            is_selectable: holds_mail,
            label: label.into(),
            scope: Some(Scope::Folder(folder_id)),
            ..of_account.clone()
        };
        state.mailboxes.push(folder(40, -1, "Projects", false));
        state.mailboxes.push(folder(41, 40, "Alpha", true));
        let label = Label {
            id: 90,
            name: "Invoices/Paid".into(),
            keyword: "".into(),
            is_auto: false,
            owner_account_id: Some(1),
            ..state.labels[0].clone()
        };
        state.labels.push(label);
        state.collapsed_folder_ids.insert(40);
        for section in ["categories", "account:1", "account-labels:1"] {
            state.collapsed_sidebar_sections.insert(section.into());
        }
    }
    let chosen = Rc::new(RefCell::new(None));
    let choose = Rc::clone(&chosen);
    app.on_select_scope(move |scope| {
        choose.replace(Some(scope.parse::<Scope>().unwrap()));
    });
    let opens = |search: &str, name: &str, detail: &str, scope: Scope| {
        app.set_active_view("calendar".into());
        settle(app);
        let found = find(app, search);
        assert_eq!(found[0], (name.to_owned(), detail.to_owned()), "{search}");
        press(app, Key::Return);
        assert!(!is_open(app), "{search}");
        assert_eq!(app.get_active_view(), "mail", "{search}");
        assert_eq!(chosen.take(), Some(scope), "{search}");
    };
    let label = |kind, id| Scope::Label { kind, id };
    let mailbox = |mailbox| Scope::Account {
        account_id: 1,
        mailbox,
    };
    let paid = label(LabelKind::Account, 90);
    opens("alpha", "Alpha", "Projects · Work", Scope::Folder(41));
    opens("paid", "Invoices/Paid", "Work", paid);
    opens("drafts", "Drafts", "Work", mailbox(StandardMailbox::Drafts));
    opens("snoozed", "Snoozed", "", Scope::Snoozed);
    let news = {
        let state = inbox.state.borrow();
        let news = state.labels.iter().find(|label| label.name == "News");
        news.unwrap().id
    };
    opens("news", "News", "", label(LabelKind::Category, news));

    // The folder that only holds folders has no mail to show.
    assert_eq!(names(&find(app, "projects")), ["Alpha"]);
    press(app, Key::Escape);

    // An account opens on its inbox, also by its address.
    let address = "fixture@example.test";
    opens(address, "Work", address, mailbox(StandardMailbox::Inbox));

    // With two accounts, each mailbox of all of them has its own name.
    {
        let mut state = inbox.state.borrow_mut();
        let mut second = state.connected_accounts[0].clone();
        second.id = 2;
        state.connected_accounts.push(second);
    }
    opens("unified in", "Unified Inbox", "", Scope::UNIFIED_INBOX);
    let starred = Scope::Unified(StandardMailbox::Starred);
    opens("unified st", "Unified Starred", "", starred);
}

#[test]
fn settings_open_on_the_one_chosen() {
    let inbox = open_app();
    let app = &inbox.app;
    let undo_send = ("Undo send".to_owned(), "Settings · General".to_owned());
    assert_eq!(find(app, "undo send")[0], undo_send);
    press(app, Key::Return);
    assert_eq!(app.get_active_view(), "settings");
    assert_eq!(app.get_settings_tab(), "General");
    assert_eq!(app.get_settings_search(), "Undo send");
    assert!(!app.get_settings_search_requested(), "Settings took it");

    // A page opens without the last search, also while Settings shows.
    let network = ("Network".to_owned(), "Settings".to_owned());
    assert_eq!(find(app, "network")[0], network);
    press(app, Key::Return);
    assert_eq!(app.get_settings_tab(), "Network");
    assert_eq!(app.get_settings_search(), "");
    assert!(!app.get_settings_search_requested());

    // What this device doesn't have isn't offered.
    app.set_spelling_available(false);
    assert!(find(app, "check spelling").is_empty());
    press(app, Key::Escape);
    app.set_spelling_available(true);
    assert_eq!(find(app, "check spelling").len(), 1);
}

/// Settings looks for a setting by the title the palette has for it, so that
/// title is one it finds.
#[test]
fn settings_finds_every_setting_by_its_title() {
    let inbox = open_app();
    let dialog = include_str!("../../ui/dialogs/settings-dialog.slint");
    let (_, terms) = dialog
        .split_once("pure function general-card-terms")
        .unwrap();
    let (terms, _) = terms.split_once("\n    }\n").unwrap();
    let palette = inbox.app.global::<CommandPaletteUi>();
    for setting in palette.invoke_settings(true, true, true, true).iter() {
        let title = setting.title;
        let known = setting.page != "General" || terms.contains(&format!("@tr(\"{title}\")"));
        assert!(known, "{title}");
    }
}

#[test]
fn a_long_list_says_how_many_it_leaves_out() {
    let inbox = open_app();
    let app = &inbox.app;
    {
        let mut state = inbox.state.borrow_mut();
        let entry = state.mailboxes.iter().find(|entry| !entry.is_account);
        let entry = entry.unwrap().clone();
        state.mailboxes.extend((100..160).map(|id| MailboxEntry {
            folder_id: id,
            is_standard: false,
            label: format!("Case {id}"),
            scope: Some(Scope::Folder(id)),
            ..entry.clone()
        }));
    }
    assert_eq!(find(app, "case ").len(), MOST_ROWS);
    assert_eq!(app.global::<CommandPaletteUi>().get_matches(), 60);
}
