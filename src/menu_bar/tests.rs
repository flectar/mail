use super::*;
use crate::mail_render_projection::fixture_mailboxes;
use crate::reader_window_tests::{Inbox, inbox};
use std::collections::{BTreeMap, HashSet};

/// The app with two conversations in its inbox and its window open: 1 is
/// unread and 2 is read.
fn open_app() -> (Inbox, Menus, Rc<Front>) {
    let inbox = inbox();
    let app = &inbox.app;
    app.set_connected_accounts(ModelRc::new(VecModel::from(vec![AccountRow {
        id: 1,
        ..Default::default()
    }])));
    app.set_startup_hydrated(true);
    app.global::<LocalMailUi>().set_can_send(true);
    app.window().set_size(slint::PhysicalSize::new(1200, 800));
    app.show().unwrap();
    slint::platform::update_timers_and_animations();
    let menus = Menus::new(app);
    menus.mail.replace(Rc::downgrade(&inbox.state));
    let front = Rc::new(Front::Main(app.clone_strong()));
    (inbox, menus, front)
}

/// The items in ui/menu-bar.slint, by their ids and in order.
fn listed() -> Vec<&'static str> {
    include_str!("../../ui/menu-bar.slint")
        .split("{ id: \"")
        .skip(1)
        .map(|item| item.split('"').next().unwrap())
        .collect()
}

fn opens(id: &str) -> bool {
    id.starts_with("menu") || id.starts_with("submenu")
}

#[test]
fn every_item_has_one_command_and_every_menu_closes() {
    let inbox = inbox();
    let menus = Menus::new(&inbox.app);
    let mut open = 0;
    let mut seen = HashSet::new();
    for id in listed() {
        match id {
            "line" => assert!(open > 0, "a line is outside the menus"),
            "end" => open -= 1,
            _ if opens(id) => open += 1,
            _ => {
                assert!(open > 0, "{id} is outside the menus");
                assert!(seen.insert(id), "{id} is there twice");
                // An id that nothing knows fails a debug assertion.
                menus.command(None, id);
                assert!(system_action(id).is_none() || edit_action(id).is_none());
            }
        }
        assert!(open >= 0, "a menu closes twice");
    }
    assert_eq!(open, 0, "a menu stays open");

    // Every key belongs to an item that is there.
    let keys = FORMAT_KEYS.iter().chain(STANDARD_KEYS).map(|(id, _)| id);
    for id in keys.chain(CHOSEN_KEYS) {
        assert!(seen.contains(id), "{id} has a key and no item");
    }
    for id in DOCK_ITEMS {
        assert!(seen.contains(id), "{id} is in the Dock and in no menu");
    }
}

#[test]
fn a_key_is_one_items() {
    let inbox = inbox();
    crate::shortcuts::apply(&inbox.app, &BTreeMap::new());
    let holder = |writing, tabs, parts: &str| {
        let wanted = Chord::from_parts(parts.split(' '));
        let holders: Vec<_> = keys(writing, tabs)
            .into_iter()
            .filter(|(_, key)| key.overlaps(&wanted))
            .map(|(id, _)| id)
            .collect();
        assert!(holders.len() < 2, "{parts} belongs to {holders:?}");
        holders.first().copied()
    };
    for (writing, tabs) in [(false, false), (false, true), (true, false), (true, true)] {
        for (_, key) in keys(writing, tabs) {
            // Without Command or Control a key would act on what is typed.
            assert!(key.control || key.meta || key.key.as_str() >= "\u{F704}");
            let held = keys(writing, tabs);
            let held = held.iter().filter(|(_, other)| other.overlaps(&key));
            assert_eq!(held.count(), 1, "{key:?}");
        }
    }

    // A message being written has these keys for its own tools.
    assert_eq!(holder(false, true, "Control u"), Some("message-source"));
    assert_eq!(holder(true, true, "Control u"), Some("format:underline"));
    assert_eq!(holder(false, true, "Control k"), Some("search"));
    assert_eq!(holder(true, true, "Control k"), Some("format:link"));
    assert_eq!(holder(true, true, "Control 8"), None);
    assert_eq!(holder(true, true, "Control Shift 8"), Some("format:bullet"));

    // Without tabs their key closes the window, as in Safari with one tab.
    assert_eq!(holder(false, true, "Control w"), Some("close-tab"));
    assert_eq!(holder(false, false, "Control w"), Some("close-window"));
    assert_eq!(holder(false, true, "Control Shift w"), Some("close-window"));

    // A key given to an action in Settings moves there with it.
    let changed = BTreeMap::from([(
        crate::shortcuts::system().to_owned(),
        BTreeMap::from([(
            "archive".to_owned(),
            vec![vec!["Control".to_owned(), "k".to_owned()]],
        )]),
    )]);
    crate::shortcuts::apply(&inbox.app, &changed);
    assert_eq!(holder(false, true, "Control k"), Some("archive"));
}

#[test]
fn the_text_being_written_has_its_own_keys_first() {
    // Move and Copy to a folder have the keys that paste without formatting.
    for id in ["undo", "cut", "paste", "send", "format:bold", "move-to"] {
        assert!(works_on_text(id), "{id}");
    }
    for id in ["paste-plain", "compose", "archive", "find", "close-window"] {
        assert!(!works_on_text(id), "{id}");
    }
}

#[test]
fn command_reads_the_letter_a_key_is_named_for() {
    for (plain, typed, option, key) in [
        // US
        ("c", "c", false, "c"),
        ("V", "v", false, "V"),
        ("a", "å", true, "a"),
        ("+", "=", false, "+"),
        // Russian, Hebrew and Arabic: Command types the Latin letter.
        ("с", "c", false, "c"),
        ("/", "q", false, "q"),
        ("{", "V", false, "V"),
        ("ф", "a", true, "a"),
        // Dvorak that turns into QWERTY with Command.
        ("j", "c", false, "c"),
        // Option types signs of its own on Latin layouts.
        ("l", "a", true, "l"),
    ] {
        assert_eq!(command_text(plain, typed, option), key, "{plain} {typed}");
    }
}

#[test]
fn named_keys_have_the_text_of_the_side_they_go_to() {
    // The key labeled delete on a Mac, forward delete, Return and Enter.
    assert_eq!(pressed_key("\u{7f}"), "\u{8}");
    assert_eq!(pressed_key("\u{F728}"), "\u{7f}");
    assert_eq!(pressed_key("\r"), "\n");
    assert_eq!(pressed_key("\u{3}"), "\n");
    assert_eq!(pressed_key("\u{19}"), "\t");
    assert_eq!(pressed_key("\u{F700}"), "\u{F700}");
    assert_eq!(item_key("\n"), "\r");
    // A menu item has Slint's own codes for the two delete keys.
    assert_eq!(item_key("\u{8}"), "\u{8}");
    assert_eq!(shown_key("\u{7f}"), "\u{7f}");
}

/// A key does nothing to the open message while a folder has the ring, and a
/// click in the menu still does (#1902).
#[test]
fn keys_leave_mail_alone_while_the_folders_have_the_keyboard() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    app.set_has_selected(true);
    let commands = app.global::<MenuCommands>();
    let left_alone = |id| folders_have_keys(&front, id);
    assert!(!left_alone("trash"));
    commands.set_folders_have_keys(true);
    for id in [
        "trash",
        "archive",
        "spam",
        "toggle-read",
        "move-to",
        "reply",
        "select-all",
    ] {
        assert!(left_alone(id), "{id}");
        assert!(menus.command(Some(&front), id).is_some(), "{id}");
    }
    for id in [
        "compose",
        "search",
        "check-all-mail",
        "next-tab",
        "undo",
        "sidebar",
        "quit",
    ] {
        assert!(!left_alone(id), "{id}");
    }
    // Another view has no such folders.
    app.set_active_view("calendar".into());
    assert!(!left_alone("trash"));
}

#[test]
fn message_commands_follow_the_mail_they_act_on() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    let opposite = |id| {
        menus
            .command(Some(&front), id)
            .map(|command| command.opposite)
    };
    // No row has the cursor, with a conversation open and without one.
    let commands = app.global::<MenuCommands>();
    commands.set_cursor_row(-1);
    app.set_has_selected(true);
    assert_eq!(opposite("archive"), Some(false));
    app.set_has_selected(false);
    assert_eq!(opposite("archive"), None);

    commands.set_cursor_row(1);
    assert_eq!(opposite("toggle-read"), Some(false));
    commands.set_cursor_row(2);
    assert_eq!(opposite("toggle-read"), Some(true));
    assert_eq!(opposite("toggle-star"), Some(false));
    assert_eq!(opposite("archive"), Some(false));

    // Checked rows come first, and one that is unread makes them unread.
    inbox.state.borrow_mut().checked_ids = HashSet::from([1, 2]);
    app.set_mail_selection_count(2);
    assert_eq!(opposite("toggle-read"), Some(false));
    let before = commands.get_asked();
    (menus.command(Some(&front), "toggle-read").unwrap().run)();
    assert_eq!(commands.get_asked(), before + 1);
    assert_eq!(commands.get_command(), "message");
    assert_eq!(commands.get_argument(), "toggle_read");

    // Mail in the trash is deleted for good, whichever folder is open, once
    // all that is checked is there.
    let throw_away = |id| {
        let mut state = inbox.state.borrow_mut();
        let row = state.messages.iter_mut().find(|row| row.id == id);
        row.unwrap().in_trash = InTrash::All;
    };
    assert_eq!(opposite("trash"), Some(false));
    app.set_trash_view(true);
    throw_away(1);
    assert_eq!(opposite("trash"), Some(false));
    app.set_trash_view(false);
    throw_away(2);
    assert_eq!(opposite("trash"), Some(true));
    (menus.command(Some(&front), "trash").unwrap().run)();
    assert_eq!(commands.get_argument(), "delete_permanently");

    // A question covers the mail, and new mail can still come.
    app.global::<MovePickerUi>().set_open(true);
    assert_eq!(opposite("trash"), None);
    assert_eq!(opposite("compose"), None);
    assert_eq!(opposite("check-all-mail"), Some(false));
    app.global::<MovePickerUi>().set_open(false);

    // The app also runs without a window in front, or without any.
    assert!(menus.command(None, "compose").is_some());
    assert!(menus.command(None, "archive").is_none());
}

/// Reply to list names the list's address, and is gray without one.
#[test]
fn reply_to_list_names_the_address() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    app.set_has_selected(true);
    let title = || {
        menus
            .command(Some(&front), "reply-list")
            .map(|command| command.title.unwrap().to_string())
    };
    assert_eq!(title(), None);
    let email = app.global::<EmailReader>();
    email.on_email_within(|address, room| {
        crate::mail_render_projection::email_within(&address, room).into()
    });
    email.set_reply_list("users@lists.example".into());
    assert_eq!(title().as_deref(), Some("Reply to users@lists.example"));
    let long = format!("{}@lists.example", "discussion-".repeat(9));
    email.set_reply_list(long.into());
    let shown = title().unwrap();
    assert!(shown.starts_with("Reply to discussion-"), "{shown}");
    assert!(shown.ends_with("…@lists.example"), "{shown}");
    app.global::<ReaderUi>().set_selected_is_draft(true);
    assert_eq!(title(), None);
}

/// Continue editing opens the draft that is open, or one beside the message
/// that is.
#[test]
fn continue_editing_needs_a_draft_in_the_conversation() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    app.set_has_selected(true);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let list = Rc::clone(&asked);
    app.on_compose_message_action(move |action| list.borrow_mut().push(action.to_string()));
    let command = || menus.command(Some(&front), "edit-draft");
    let reader = app.global::<ReaderUi>();
    assert!(command().is_none());
    reader.set_draft_beside(true);
    (command().unwrap().run)();
    assert!(menus.command(Some(&front), "reply").is_some());
    reader.set_draft_beside(false);
    reader.set_selected_is_draft(true);
    (command().unwrap().run)();
    assert_eq!(*asked.borrow(), ["edit_draft"; 2]);
}

/// Mail in a mailbox someone shares to be read keeps the commands that change
/// nothing there, as in the list and in a conversation.
#[test]
fn commands_follow_what_a_mails_folder_allows() {
    const READ_ONLY: RowRights = RowRights {
        archive: false,
        spam: false,
        trash: false,
        remove: false,
        mark_read: false,
        set_keywords: false,
        edit_drafts: false,
        unsent: false,
    };
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    let changing = [
        "toggle-read",
        "toggle-star",
        "move-to",
        "archive",
        "spam",
        "trash",
    ];
    let offered = || {
        assert!(menus.command(Some(&front), "copy-to").is_some());
        changing
            .into_iter()
            .filter(|id| menus.command(Some(&front), id).is_some())
            .collect::<Vec<_>>()
    };
    let allow = |rights| {
        let mut state = inbox.state.borrow_mut();
        let row = state.messages.iter_mut().find(|row| row.id == 1);
        row.unwrap().rights = rights;
    };

    let commands = app.global::<MenuCommands>();
    commands.set_cursor_row(1);
    assert_eq!(offered(), changing);
    let only = |give: fn(&mut RowRights)| {
        let mut rights = READ_ONLY;
        give(&mut rights);
        allow(rights);
        offered()
    };
    let nothing: [&str; 0] = [];
    assert_eq!(only(|_| ()), nothing);
    assert_eq!(only(|rights| rights.mark_read = true), ["toggle-read"]);
    assert_eq!(only(|rights| rights.set_keywords = true), ["toggle-star"]);
    assert_eq!(only(|rights| rights.remove = true), ["move-to"]);
    assert_eq!(only(|rights| rights.archive = true), ["archive"]);
    assert_eq!(only(|rights| rights.spam = true), ["spam"]);
    assert_eq!(only(|rights| rights.trash = true), ["trash"]);
    // Deleting for good takes the mail out of its folder.
    let throw_away = |in_trash| {
        let mut state = inbox.state.borrow_mut();
        let row = state.messages.iter_mut().find(|row| row.id == 1);
        row.unwrap().in_trash = in_trash;
    };
    throw_away(InTrash::All);
    assert_eq!(only(|rights| rights.trash = true), nothing);
    assert_eq!(only(|rights| rights.remove = true), ["move-to", "trash"]);
    throw_away(InTrash::None);

    // Of the checked rows, what any of them allows.
    allow(READ_ONLY);
    inbox.state.borrow_mut().checked_ids = HashSet::from([1]);
    app.set_mail_selection_count(1);
    assert_eq!(offered(), nothing);
    inbox.state.borrow_mut().checked_ids = HashSet::from([1, 2]);
    app.set_mail_selection_count(2);
    assert_eq!(offered(), changing);
    inbox.state.borrow_mut().checked_ids.clear();
    app.set_mail_selection_count(0);

    // The open conversation, whose own limits its reader has.
    commands.set_cursor_row(-1);
    app.set_has_selected(true);
    assert_eq!(offered(), changing);
    app.global::<MailLimitsUi>()
        .set_selected(mail_limits::limits(READ_ONLY));
    assert_eq!(offered(), nothing);

    // The whole list, as in its folder's menu in the sidebar.
    let marks_all = || menus.command(Some(&front), "mark-all-read").is_some();
    assert!(marks_all());
    {
        let mut state = inbox.state.borrow_mut();
        state.mailboxes = fixture_mailboxes(&state.messages);
        let mut folders = state.mailboxes.iter_mut();
        let folder = folders.find(|entry| entry.scope.is_some()).unwrap();
        folder.mail_rights.mark_read = false;
        state.scope = folder.scope.unwrap();
    }
    assert!(!marks_all());
}

#[test]
fn calendar_follows_the_switch_and_an_invitation_can_turn_it_back_on() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    settings_controller::register_settings_preference_callbacks(
        app,
        &inbox.state,
        inbox.runtime.handle(),
    );
    let sections = app.global::<SectionsUi>();
    let rows = inbox.state.borrow().messages.clone();
    let windows = app.global::<ReaderWindows>();
    let available = || menus.command(Some(&front), "view:calendar").is_some();
    let saved = || {
        inbox
            .runtime
            .block_on(inbox.core.load_settings())
            .unwrap()
            .sections
    };
    let reader = |id| reader_window::host(id).unwrap().upgrade().unwrap();
    windows.invoke_open(rows[0].id);
    assert!(available() && reader(1).global::<SectionsUi>().get_calendar());
    // A changed event must remain reachable until it is saved or closed.
    app.set_calendar_editor_open(true);
    app.global::<CalendarEditorForm>().on_unchanged(|| false);
    sections.invoke_save_calendar(false);
    assert!(available() && saved().calendar && app.get_calendar_editor_open());
    app.global::<CalendarEditorForm>().on_unchanged(|| true);
    sections.invoke_save_calendar(false);
    assert!(!app.get_calendar_editor_open());
    windows.invoke_open(rows[1].id);
    assert!(!available() && !saved().calendar && saved().contacts);
    assert!(!reader(1).global::<SectionsUi>().get_calendar());
    assert!(!reader(2).global::<SectionsUi>().get_calendar());
    reader(2).global::<SectionsUi>().invoke_save_calendar(true);
    assert!(available() && saved().calendar);
    assert!(reader(1).global::<SectionsUi>().get_calendar());
    assert!(reader(2).global::<SectionsUi>().get_calendar());
}

#[test]
fn the_contacts_menu_and_every_reader_follow_the_saved_choice() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    settings_controller::register_settings_preference_callbacks(
        app,
        &inbox.state,
        inbox.runtime.handle(),
    );
    let sections = app.global::<SectionsUi>();
    let rows = inbox.state.borrow().messages.clone();
    let windows = app.global::<ReaderWindows>();
    let available = || menus.command(Some(&front), "view:contacts").is_some();
    let saved = || {
        inbox
            .runtime
            .block_on(inbox.core.load_settings())
            .unwrap()
            .sections
            .contacts
    };
    let visible = |id| {
        reader_window::host(id)
            .unwrap()
            .upgrade()
            .unwrap()
            .global::<SectionsUi>()
            .get_contacts()
    };
    windows.invoke_open(rows[0].id);
    assert!(available() && visible(1));
    sections.invoke_save_contacts(false);
    windows.invoke_open(rows[1].id);
    assert!(!available() && !visible(1) && !visible(2));
    assert!(menus.command(Some(&front), "view:mail").is_some());
    assert!(!saved());
    sections.invoke_save_contacts(true);
    assert!(available() && visible(1) && visible(2));
    assert!(saved());
}

#[test]
fn a_conversations_window_acts_on_its_own_conversation() {
    let (inbox, menus, _) = open_app();
    let rows = inbox.state.borrow().messages.clone();
    let unread = rows.iter().find(|row| row.unread).unwrap();
    let windows = inbox.app.global::<ReaderWindows>();
    windows.invoke_open(unread.id);
    let window = reader_window::host(1).unwrap().upgrade().unwrap();
    let front = Rc::new(Front::Conversation(window));
    let command = |id| menus.command(Some(&front), id);

    // The mail behind the window has its own cursor and checked rows.
    inbox.state.borrow_mut().checked_ids = HashSet::from([1, 2]);
    inbox.app.set_mail_selection_count(2);
    assert!(!command("toggle-read").unwrap().opposite);
    assert!(reader_window::waits_to_mark_read(1));
    (command("toggle-read").unwrap().run)();
    assert!(!reader_window::waits_to_mark_read(1));
    // Mail takes one action at a time.
    for _ in 0..400 {
        if !mail_work::actions_pending(&inbox.state.borrow()) {
            break;
        }
        inbox
            .runtime
            .block_on(async { tokio::time::sleep(Duration::from_millis(5)).await });
        inbox.app.invoke_drain_action_updates();
    }
    assert!(!mail_work::actions_pending(&inbox.state.borrow()));

    // What the main window alone has is gray, and Mail has no check mark.
    for id in ["search", "sidebar", "mark-all-read", "send", "format:bold"] {
        assert!(command(id).is_none(), "{id}");
    }
    assert!(command("find").is_some());
    assert!(!command("view:mail").unwrap().checked);

    (command("archive").unwrap().run)();
    assert_eq!(reader_window::open_windows(), 0);
}

#[test]
fn the_composers_tools_show_what_the_text_has() {
    let inbox = inbox();
    let menus = Menus::new(&inbox.app);
    let window = ComposerWindow::new().unwrap();
    let front = Rc::new(Front::Message(window.clone_strong()));
    let ui = window.global::<ComposerUi>();
    ui.set_open(true);
    let checked = |id: &str| {
        menus
            .command(Some(&front), id)
            .map(|command| command.checked)
    };

    assert_eq!(checked("format:bold"), Some(false));
    ui.set_bold_active(true);
    ui.set_active_size("large".into());
    ui.set_active_heading(2);
    assert_eq!(checked("format:bold"), Some(true));
    assert_eq!(checked("format:size:large"), Some(true));
    assert_eq!(checked("format:size:normal"), Some(false));
    assert_eq!(checked("format:heading:2"), Some(true));
    // A paragraph follows its text until it is told otherwise.
    assert_eq!(checked("format:align:auto"), Some(true));
    assert_eq!(checked("format:direction:auto"), Some(true));
    ui.set_active_direction("rtl".into());
    assert_eq!(checked("format:direction:auto"), Some(false));
    assert_eq!(checked("format:direction:rtl"), Some(true));
    // There is nothing to take an indent from, and no text to link.
    assert_eq!(checked("format:outdent"), None);
    assert_eq!(checked("format:link"), None);

    let commands = window.global::<MenuCommands>();
    (menus.command(Some(&front), "format:size:huge").unwrap().run)();
    assert_eq!(commands.get_command(), "format");
    assert_eq!(commands.get_argument(), "size:huge");

    // Find is for what is being written here, not for a message that is read.
    (menus.command(Some(&front), "find").unwrap().run)();
    assert_eq!(commands.get_command(), "find-in-text");

    // Something asks about the message, over it.
    commands.set_composer_asks(true);
    assert_eq!(checked("format:bold"), None);
    assert_eq!(checked("find"), None);
    commands.set_composer_asks(false);

    // A plain-text message has files and no formats.
    ui.set_plain_text(true);
    assert_eq!(checked("format:bold"), None);
    assert_eq!(checked("insert-image"), None);
    assert_eq!(checked("attach"), Some(false));

    // The mail is behind this window.
    assert!(menus.command(Some(&front), "archive").is_none());
    assert!(menus.command(Some(&front), "search").is_none());
}

#[test]
fn edit_works_on_the_field_with_the_cursor_and_leaves_no_modifier_held() {
    let (inbox, menus, front) = open_app();
    let app = &inbox.app;
    let run = |id| (menus.command(Some(&front), id).unwrap().run)();
    assert!(!front.typing());
    assert!(menus.command(Some(&front), "cut").is_none());

    run("search");
    slint::platform::update_timers_and_animations();
    assert!(front.typing());
    send(front.window(), "a", false);
    send(front.window(), "b", false);
    assert_eq!(app.get_search_query(), "ab");

    // Were Command still held, the letter would be a key and no text.
    run("select-all");
    send(front.window(), "c", false);
    assert_eq!(app.get_search_query(), "c");
    run("undo");
    assert_ne!(app.get_search_query(), "c");
}
