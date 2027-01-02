//! The folders of the mail sidebar from the keyboard (#1902).
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::FocusReason;
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, Rgb8Pixel, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

#[path = "../src/mail_navigation.rs"]
#[allow(dead_code, reason = "checking a range is for the app")]
mod mail_navigation;
#[path = "../src/sidebar_navigation.rs"]
mod sidebar_navigation;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    export { EmailRow, MailListEntry, MailListNavigation, MailNavigationTarget, MailboxRole, MailboxRow, MailLabelRow, SidebarNavigation, SidebarRow, SidebarRowKind, SidebarTarget } from "../ui/models.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { SavedSearchUi } from "../ui/saved-searches.slint";
    export { MenuCommands } from "../ui/shortcuts.slint";
    export { MessageSource } from "../ui/message-source.slint";
    export { TabsUi } from "../ui/components/tabs-ui.slint";
    import { MailListEntry, SidebarRow } from "../ui/models.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { ReaderUi } from "../ui/reader-ui.slint";

    export component SidebarHarness inherits Window {
        in property <[SidebarRow]> rows;
        in-out property <string> scope: "Unified Inbox";
        in property <bool> message: true;
        in property <bool> compact;
        in property <string> layout-mode: "default";
        out property <bool> list-focus-visible: view.list-focus-visible;
        in-out property <bool> collapsed;
        in-out property <string> query;
        in property <[MailListEntry]> entries;
        in-out property <bool> loading;
        in-out property <string> search;
        in property <string> filter: "All mail";
        in property <string> profile-id;
        in-out property <string> page <=> view.compact-page;
        in-out property <bool> folders-open;
        out property <string> keys-place: view.keys-place;
        callback command(string);
        init => { ReaderUi.selected_plain_text = "A made-up message."; }
        public function focus-list() { view.focus-list(true); }
        view := MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            compact: root.compact;
            layout-mode: root.layout-mode;
            sidebar_rows: root.rows;
            list_entries: root.entries;
            loading: root.loading;
            search_query <=> root.search;
            search_filter: root.filter;
            active_mail_profile: { id: root.profile-id };
            selected_scope: root.scope;
            has_selected: root.message;
            mail_sidebar_collapsed <=> root.collapsed;
            folders-open <=> root.folders-open;
            folder_filter_query <=> root.query;
            select_scope(scope) => { root.scope = scope; root.loading = true; root.command("open " + scope); }
            toggle_folder(id, open) => { root.command("folder " + id + " " + (open ? "open" : "closed")); }
            toggle_sidebar_section(key, open) => { root.command(key + " " + (open ? "open" : "closed")); }
            request_folder_create(account, parent, name, context) => { root.command("new folder"); }
            request_label_create(account, context, parent, path) => { root.command("new label"); }
            message_action(action) => { root.command("message " + action); }
            message_action_for_email(id, action) => { root.command("message " + action); }
            bulk_message_action(action) => { root.command("message " + action); }
            open_compose => { root.command("new email"); }
            check_mail_in_view => { root.command("check mail"); }
        }
    }
}

use SidebarRowKind as Kind;

/// Its clock goes on by a frame for each one drawn, however long that takes.
struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
}
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn duration_since_start(&self) -> Duration {
        self.now.get()
    }
}

fn row(kind: Kind, key: &str) -> SidebarRow {
    SidebarRow {
        key: key.into(),
        kind,
        open: true,
        show_row: true,
        ..Default::default()
    }
}

/// A folder `depth` levels down in its account. `open` says whether it shows
/// the folders in it, if it has any.
fn folder(id: i32, depth: i32, open: Option<bool>) -> SidebarRow {
    let key = format!("mailbox:1:{id}");
    SidebarRow {
        mailbox: MailboxRow {
            folder_id: id,
            label: format!("Folder {id}").into(),
            scope: format!("Folder:{id}").into(),
            is_selectable: true,
            depth,
            has_children: open.is_some(),
            expanded: open == Some(true),
            ..Default::default()
        },
        ..row(Kind::Folder, &key)
    }
}

/// The same mailbox as `folder(id)`, among the favorites.
fn favorite(id: i32) -> SidebarRow {
    SidebarRow {
        key: format!("favorite:{id}").into(),
        kind: Kind::Favorite,
        ..folder(id, 0, None)
    }
}

fn rows() -> Vec<SidebarRow> {
    vec![
        row(Kind::FavoritesSection, "favorites"),
        favorite(2),
        row(Kind::UnifiedHeading, "unified"),
        row(Kind::UnifiedInbox, "unified:Inbox"),
        row(Kind::AccountsHeading, "accounts"),
        row(Kind::Account, "account:1"),
        folder(1, 0, None),
        folder(2, 0, Some(true)),
        folder(3, 1, Some(false)),
        folder(4, 0, None),
        row(Kind::NewFolder, "new-folder:1"),
    ]
}

struct App {
    software: Rc<MinimalSoftwareWindow>,
    now: Rc<Cell<Duration>>,
    ui: SidebarHarness,
    rows: Rc<VecModel<SidebarRow>>,
    done: Rc<RefCell<Vec<String>>>,
}

impl App {
    fn new() -> Self {
        let software = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let now = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: software.clone(),
            now: Rc::clone(&now),
        }))
        .unwrap();
        let ui = SidebarHarness::new().unwrap();
        ui.global::<MotionSettings>().set_enabled(false);
        let navigation = ui.global::<SidebarNavigation>();
        navigation.on_target(sidebar_navigation::target);
        navigation.on_index(sidebar_navigation::index);
        ui.global::<MailListNavigation>()
            .on_target(mail_navigation::target);
        let done = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&done);
        ui.on_command(move |what| log.borrow_mut().push(what.to_string()));
        let model = Rc::new(VecModel::from(rows()));
        ui.set_rows(ModelRc::from(Rc::clone(&model)));
        ui.window().set_size(slint::PhysicalSize::new(1200, 700));
        ui.show().unwrap();
        let app = Self {
            software,
            now,
            ui,
            rows: model,
            done,
        };
        app.draw();
        app.ui.invoke_focus_list();
        // It may have the keyboard already, without a ring until a key.
        app.press(Key::Home);
        app
    }

    fn draw(&self) {
        for _ in 0..2 {
            self.now.set(self.now.get() + Duration::from_millis(16));
            slint::platform::update_timers_and_animations();
            self.software.request_redraw();
            self.software.draw_if_needed(|renderer| {
                renderer.render(&mut vec![Rgb8Pixel::default(); 1200 * 700], 1200);
            });
        }
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        self.draw();
    }

    fn press_with(&self, held: Key, key: impl Into<SharedString>) {
        let window = self.ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: held.into() });
        self.press(key);
        window.dispatch_event(WindowEvent::KeyReleased { text: held.into() });
        self.draw();
    }

    fn tab_to_a_row(&self) {
        for _ in 0..60 {
            self.press(Key::Tab);
            if self.at().contains(':') {
                return;
            }
        }
        panic!("Tab never comes to the folders");
    }

    fn focused(&self) -> ItemRc {
        let window = WindowInner::from_pub(self.ui.window());
        let item = window.focus_item.borrow().upgrade();
        item.expect("something has the keyboard")
    }

    /// Where the keyboard is: the key of a row, or the name of another place.
    fn at(&self) -> String {
        let mut item = Some(self.focused());
        while let Some(here) = item {
            let label = here
                .accessible_string_property(AccessibleStringProperty::Label)
                .unwrap_or_default();
            if label == "Folders" {
                let index = here
                    .accessible_string_property(AccessibleStringProperty::DelegateFocus)
                    .and_then(|index| index.parse::<usize>().ok())
                    .expect("a row has the cursor");
                return self.rows.row_data(index).unwrap().key.into();
            }
            // The list of messages, by its mailbox. It has to show its cursor.
            if label == "Unified Inbox" && self.ui.get_list_focus_visible() {
                return "the list".into();
            }
            if !label.is_empty() {
                return label.into();
            }
            item = here.parent_item(i_slint_core::item_tree::ParentItemTraversalMode::StopAtPopups);
        }
        String::new()
    }

    fn done(&self) -> Vec<String> {
        std::mem::take(&mut *self.done.borrow_mut())
    }

    /// What `look` finds of the row with this place, if the list has it, as a
    /// screen reader finds it.
    fn row<T>(&self, index: usize, look: impl Fn(&ItemRc) -> T) -> Option<T> {
        let root = ItemRc::new_root(WindowInner::from_pub(self.ui.window()).component());
        let index = index.to_string();
        root.visit_descendants(|item| {
            let place = item.accessible_string_property(AccessibleStringProperty::ItemIndex);
            // The list of messages comes after the folders.
            if place.as_deref() == Some(index.as_str()) && item.is_visible() {
                std::ops::ControlFlow::Break(look(item))
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
    }

    /// Where the row's top and bottom are in the window.
    fn shown(&self, index: usize) -> Option<(f32, f32)> {
        self.row(index, |item| {
            let top = item.map_to_window(item.geometry().origin).y;
            (top, top + item.geometry().height())
        })
    }
}

const FIELD: &str = "Find folder or label";

#[test]
fn the_keyboard_reaches_and_opens_the_folders() {
    let app = App::new();
    let list = app.at();
    assert_eq!(list, "the list");

    // F6 goes round, and Shift+F6 the other way. The folders start at the
    // open mailbox.
    app.press(Key::F6);
    let message = app.at();
    assert_ne!(message, list);
    app.press(Key::F6);
    assert_eq!(app.at(), "unified:Inbox");
    app.press(Key::F6);
    assert_eq!(app.at(), list);
    app.press_with(Key::Shift, Key::F6);
    assert_eq!(app.at(), "unified:Inbox");
    app.press_with(Key::Shift, Key::F6);
    assert_eq!(app.at(), message);
    app.press_with(Key::Shift, Key::F6);
    assert_eq!(app.at(), list);
    // The message's source is the message too.
    let source = app.ui.global::<MessageSource>();
    source.set_text("Subject: Made up".into());
    source.set_shown(true);
    app.draw();
    app.press(Key::F6);
    assert_ne!(app.at(), list);
    for place in ["unified:Inbox", list.as_str()] {
        app.press(Key::F6);
        assert_eq!(app.at(), place);
    }
    source.set_shown(false);
    app.draw();
    // Without a message there are two places.
    app.ui.set_message(false);
    for place in ["unified:Inbox", list.as_str()] {
        app.press(Key::F6);
        assert_eq!(app.at(), place);
    }
    app.ui.set_message(true);

    // The labels over a group are passed by. The last row holds the cursor,
    // and above the first one is the field.
    app.press_with(Key::Shift, Key::F6);
    app.press(Key::UpArrow);
    assert_eq!(app.at(), "favorite:2");
    app.press(Key::Home);
    assert_eq!(app.at(), "favorites");
    app.press(Key::UpArrow);
    assert_eq!(app.at(), FIELD);
    app.press(Key::DownArrow);
    assert_eq!(app.at(), "favorites");
    app.press(Key::End);
    app.press(Key::DownArrow);
    assert_eq!(app.at(), "new-folder:1");
    assert_eq!(app.done(), [""; 0]);
    app.press(Key::Return);
    assert_eq!(app.done(), ["new folder"]);

    // Left goes to the row a folder is in, or closes one, and Right opens it.
    app.press(Key::UpArrow);
    app.press(Key::UpArrow);
    assert_eq!(app.at(), "mailbox:1:3");
    app.press(Key::RightArrow);
    assert_eq!(app.done(), ["folder 3 open"]);
    app.press(Key::LeftArrow);
    assert_eq!(app.at(), "mailbox:1:2");
    app.press(Key::RightArrow);
    assert_eq!(app.at(), "mailbox:1:3");
    app.press(Key::LeftArrow);
    app.press(Key::LeftArrow);
    assert_eq!(app.done(), ["folder 2 closed"]);
    app.press(Key::UpArrow);
    app.press(Key::LeftArrow);
    assert_eq!(app.at(), "account:1");
    app.press(Key::Return);
    assert_eq!(app.done(), ["account:1 closed"]);

    // A screen reader hears of a folder whether it is open, on the row itself.
    let open = |index: usize| {
        app.row(index, |row| {
            row.accessible_string_property(AccessibleStringProperty::Expandable)
                .filter(|expandable| expandable == "true")?;
            row.accessible_string_property(AccessibleStringProperty::Expanded)
        })
        .flatten()
    };
    assert_eq!(open(7).as_deref(), Some("true"));
    assert_eq!(open(8).as_deref(), Some("false"));
    assert_eq!(open(9), None);

    // Enter and Space open a mailbox and go to its messages. The favorite and
    // the folder in the account are the same one, and the cursor stays on the
    // row it was on.
    app.press(Key::F6);
    for (key, start, moves) in [(Key::Return, Key::Home, 1), (Key::Space, Key::End, 2)] {
        app.press_with(Key::Shift, Key::F6);
        app.press(start);
        for _ in 0..moves {
            app.press(if start == Key::Home {
                Key::DownArrow
            } else {
                Key::UpArrow
            });
        }
        let row = app.at();
        app.press(key);
        assert_eq!(app.at(), list);
        assert_eq!(app.done().len(), 1, "{row}");
        app.press_with(Key::Shift, Key::F6);
        assert_eq!(app.at(), row);
        app.press(Key::F6);
    }
    assert_eq!(app.ui.get_scope(), "Folder:3");

    // No key of the folders touches the open message, and what needs none
    // works as elsewhere.
    app.press_with(Key::Shift, Key::F6);
    for key in ["a", "j", "m", "s", "1"] {
        app.press(key);
    }
    app.press(Key::Delete);
    app.press(Key::Backspace);
    assert_eq!(app.done(), [""; 0]);
    assert_eq!(app.at(), "mailbox:1:3");
    app.press(Key::F5);
    app.press_with(Key::Control, "n");
    assert_eq!(app.done(), ["check mail", "new email"]);
    app.press("/");
    assert_ne!(app.at(), "mailbox:1:3");
}

fn message(id: i32) -> MailListEntry {
    MailListEntry {
        email: EmailRow {
            id,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The list of the open mailbox, as the app shows it.
fn show_list(ui: &SidebarHarness, ids: std::ops::Range<i32>) {
    ui.set_entries(ModelRc::new(VecModel::from(
        ids.map(message).collect::<Vec<_>>(),
    )));
    ui.set_loading(false);
    let tabs = ui.global::<TabsUi>();
    tabs.set_list_replaced(tabs.get_list_replaced() + 1);
}

/// The ring is on a message of a mailbox opened from the folders as soon as its
/// list is there, at once or a moment later, and in the minimal layout too.
#[test]
fn the_list_shows_the_cursor_once_it_is_there() {
    let app = App::new();
    // The message that the ring is around.
    let ring = || app.ui.global::<MenuCommands>().get_cursor_row();
    let at_once = Rc::new(Cell::new(0));
    let (ui, first) = (app.ui.as_weak(), Rc::clone(&at_once));
    app.ui.on_command(move |what| {
        if first.get() > 0 && what.starts_with("open ") {
            show_list(&ui.unwrap(), first.get()..first.get() + 2);
        }
    });
    show_list(&app.ui, 1..3);
    app.draw();
    let mut first = 1;
    for layout in ["default", "minimal"] {
        app.ui.set_layout_mode(layout.into());
        app.draw();
        for comes in ["at once", "after the last rows", "after an empty list"] {
            if layout == "minimal" {
                // The folders are only Tabs away from a message that is alone.
                app.ui.set_page("message".into());
                app.draw();
                app.tab_to_a_row();
            } else {
                app.press_with(Key::Shift, Key::F6);
            }
            // The two mailboxes at the end take turns, so that each one opens.
            app.press(Key::End);
            app.press(Key::UpArrow);
            if first % 4 == 3 {
                app.press(Key::UpArrow);
            }
            assert!(app.at().starts_with("mailbox:"), "{}", app.at());
            first += 2;
            at_once.set(if comes == "at once" { first } else { 0 });
            app.press(Key::Return);
            if comes != "at once" {
                assert_eq!(ring(), -1, "no message of the last list");
                if comes == "after an empty list" {
                    app.ui.set_entries(ModelRc::default());
                    app.draw();
                    assert_eq!(ring(), -1);
                }
                show_list(&app.ui, first..first + 2);
                app.draw();
            }
            assert_eq!(ring(), first, "{layout}, {comes}");
        }
    }
    // A key has moved on, so a list that takes this one's place starts
    // without a cursor, as before.
    app.press(Key::DownArrow);
    show_list(&app.ui, 90..92);
    app.draw();
    assert_eq!(ring(), -1);
}

/// The ring was asked for in one list. Whatever other list comes instead of it,
/// or after it, has none, as its first message can be out of view.
#[test]
fn no_other_list_gets_the_cursor() {
    type Change = fn(&SidebarHarness);
    // As the app shows a tab: the place, the rows and then the mailbox.
    fn tab(ui: &SidebarHarness, scope: &str) {
        let tabs = ui.global::<TabsUi>();
        ui.set_loading(false);
        tabs.set_list_restore(900.0);
        tabs.set_list_restore_view(format!("{scope}\n\nAll mail").into());
        tabs.set_list_restore_request(tabs.get_list_restore_request() + 1);
        tabs.set_list_replaced(tabs.get_list_replaced() + 1);
        ui.set_entries(ModelRc::new(VecModel::from(
            (41..81).map(message).collect::<Vec<_>>(),
        )));
        ui.set_scope(scope.into());
    }
    let changes: [(&str, Change); 7] = [
        ("another tab", |ui| tab(ui, "Folder:1")),
        ("a tab of the same mailbox", |ui| tab(ui, &ui.get_scope())),
        ("the folder is gone", |ui| {
            ui.set_scope("Unified Inbox".into());
            show_list(ui, 41..81);
        }),
        ("a search begins", |ui| {
            ui.set_search("made up".into());
            show_list(ui, 41..81);
        }),
        ("a search ends", |ui| {
            ui.set_search("".into());
            show_list(ui, 41..81);
        }),
        ("a filter", |ui| {
            ui.set_filter("Unread".into());
            show_list(ui, 41..81);
        }),
        ("another profile", |ui| {
            ui.set_profile_id("work".into());
            show_list(ui, 41..81);
        }),
    ];
    let app = App::new();
    let ring = || app.ui.global::<MenuCommands>().get_cursor_row();
    let tabs = app.ui.global::<TabsUi>();
    app.ui.set_message(false);
    let open = |search: &str| {
        app.ui.set_search(search.into());
        app.ui.set_filter("All mail".into());
        app.ui.set_profile_id("".into());
        app.draw();
        app.press_with(Key::Shift, Key::F6);
        app.press(Key::End);
        app.press(Key::UpArrow);
        assert_eq!(app.at(), "mailbox:1:4");
        app.press(Key::Return);
        app.ui.set_entries(ModelRc::default());
        app.draw();
        assert_eq!(ring(), -1);
        assert_eq!(tabs.get_list_restore(), -1.0, "it starts at its top");
    };
    for (name, change) in changes {
        for waits in [true, false] {
            open(if name == "a search ends" {
                "before"
            } else {
                ""
            });
            if !waits {
                show_list(&app.ui, 1..41);
                app.draw();
                assert_eq!(ring(), 1, "{name}");
            }
            change(&app.ui);
            app.draw();
            let case = format!("{name}, the list waits: {waits}");
            assert_eq!(ring(), -1, "{case}");
            if name.contains("tab") {
                assert_eq!(tabs.get_list_restore(), 900.0, "{case}");
            }
            app.done();
            app.press(Key::Delete);
            assert_eq!(app.done(), Vec::<String>::new(), "{case}");
        }
    }

    // More of the same list leaves the ring where it is.
    open("");
    show_list(&app.ui, 1..41);
    app.draw();
    let more = (1..81).map(message).collect::<Vec<_>>();
    app.ui.set_entries(ModelRc::new(VecModel::from(more)));
    app.draw();
    assert_eq!(ring(), 1);
    // The list starts over, as when it is turned around.
    show_list(&app.ui, 1..41);
    app.draw();
    assert_eq!(ring(), -1);
    // A mailbox without mail gets some later.
    open("");
    app.ui.set_loading(false);
    app.draw();
    show_list(&app.ui, 1..2);
    app.draw();
    assert_eq!(ring(), -1);
}

#[test]
fn the_cursor_stays_with_its_row_while_the_rows_change() {
    let app = App::new();
    app.press_with(Key::Shift, Key::F6);
    app.press(Key::End);
    app.press(Key::UpArrow);
    assert_eq!(app.at(), "mailbox:1:4");
    // New mailboxes above it don't move it.
    app.rows.insert(1, favorite(7));
    app.draw();
    assert_eq!(app.at(), "mailbox:1:4");
    // A mailbox opened in another way takes it along.
    app.ui.set_scope("Folder:1".into());
    app.draw();
    assert_eq!(app.at(), "mailbox:1:1");
    // Its row goes, and then every row, as for another profile.
    app.press(Key::DownArrow);
    let index = sidebar_navigation::index(app.ui.get_rows(), "mailbox:1:2".into());
    app.rows.remove(index as usize);
    app.draw();
    assert_eq!(app.at(), "mailbox:1:1");
    app.rows.set_vec(Vec::new());
    app.draw();
    app.ui.set_scope("Unified Inbox".into());
    // The accounts can come before the open mailbox, which takes the cursor
    // from the first row unless a key has moved it.
    for moves in [false, true] {
        app.rows.set_vec(vec![
            row(Kind::Account, "account:8"),
            row(Kind::Account, "account:9"),
        ]);
        app.draw();
        assert_eq!(app.at(), "account:8");
        if moves {
            app.press(Key::DownArrow);
        }
        app.rows.push(row(Kind::UnifiedInbox, "unified:Inbox"));
        app.draw();
        assert_eq!(app.at(), if moves { "account:9" } else { "unified:Inbox" });
    }

    // An account folded with the mouse takes the cursor of a folder in it.
    app.rows.set_vec(rows());
    app.ui.set_scope("Folder:3".into());
    app.draw();
    assert_eq!(app.at(), "mailbox:1:3");
    for index in (6..11).rev() {
        app.rows.remove(index);
    }
    app.rows.set_row_data(
        5,
        SidebarRow {
            open: false,
            ..row(Kind::Account, "account:1")
        },
    );
    app.draw();
    assert_eq!(app.at(), "account:1");

    // A row far down comes into view, and Home shows the first again.
    let many = (0..80).map(|id| folder(id, 0, None)).collect::<Vec<_>>();
    app.rows.set_vec(many);
    app.draw();
    app.press(Key::End);
    assert_eq!(app.at(), "mailbox:1:79");
    let (top, bottom) = app.shown(79).expect("the last row is there");
    assert!(top > 0.0 && bottom <= 700.0, "{top} to {bottom}");
    // A page goes as far as the list shows, and ends at the first row.
    app.press(Key::PageUp);
    let page: usize = app.at()["mailbox:1:".len()..].parse().unwrap();
    assert!((50..75).contains(&page), "{page}");
    app.press(Key::PageDown);
    assert_eq!(app.at(), "mailbox:1:79");
    for _ in 0..12 {
        app.press(Key::PageUp);
    }
    assert_eq!(app.at(), "mailbox:1:0");
    let (top, _) = app.shown(0).expect("the first row is there");
    assert!(top > 0.0, "{top}");

    // The sidebar folds under the cursor, and F6 passes it by after that.
    app.ui.set_collapsed(true);
    app.draw();
    let list = app.at();
    assert_eq!(list, "the list");
    app.press(Key::F6);
    app.press(Key::F6);
    assert_eq!(app.at(), list);
    app.ui.set_collapsed(false);
    app.draw();

    // Down in the field goes to the folder it found, past the account, which
    // stays as it is while something is typed.
    app.press_with(Key::Shift, Key::F6);
    app.press(Key::Home);
    app.press(Key::UpArrow);
    app.press("4");
    app.rows
        .set_vec(vec![row(Kind::Account, "account:1"), folder(4, 0, None)]);
    app.draw();
    app.press(Key::DownArrow);
    assert_eq!(app.at(), "mailbox:1:4");
    app.press(Key::UpArrow);
    assert_eq!(app.at(), "account:1");
    app.done();
    app.press(Key::Return);
    app.press(Key::LeftArrow);
    assert_eq!(app.done(), [""; 0]);
    // Without a match the field keeps the keyboard.
    app.press(Key::UpArrow);
    assert_eq!(app.at(), FIELD);
    app.rows.set_vec(Vec::new());
    app.draw();
    app.press(Key::DownArrow);
    assert_eq!(app.at(), FIELD);
}

#[test]
fn tab_stops_once_at_the_rows_and_a_phone_shows_no_keyboard() {
    let app = App::new();
    app.press_with(Key::Shift, Key::F6);
    app.press(Key::Home);
    app.press(Key::UpArrow);
    assert_eq!(app.at(), FIELD);
    // Tab passes the button that empties the field when there is one.
    app.press(Key::Tab);
    assert_eq!(app.at(), "unified:Inbox");
    app.press(Key::DownArrow);
    // The next stop is no row, but a button over the accounts or the list.
    app.press(Key::Tab);
    let next = app.at();
    assert!(!next.contains(':'), "{next}");
    app.press_with(Key::Shift, Key::Tab);
    assert_eq!(app.at(), "unified:Inbox");

    // A click on a row opens it and leaves the keyboard where it was.
    app.ui.invoke_focus_list();
    app.draw();
    let list = app.at();
    let (top, bottom) = app.shown(6).unwrap();
    let position = LogicalPosition::new(100.0, (top + bottom) / 2.0);
    let window = app.ui.window();
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    app.draw();
    assert_eq!(app.done(), ["open Folder:1"]);
    assert_eq!(app.at(), list);

    // A phone's folders are a drawer. F6 leaves them out, and above the first
    // row is no way to the field.
    app.ui.set_compact(true);
    app.draw();
    app.press(Key::F6);
    assert_eq!(app.at(), list);
    app.ui.set_folders_open(true);
    app.draw();
    app.tab_to_a_row();
    assert_eq!(app.at(), "mailbox:1:1");
    app.press(Key::Home);
    app.press(Key::UpArrow);
    assert_eq!(app.at(), "favorites");

    // A saved search from there closes the drawer too, and its list has the
    // keyboard.
    let search = SidebarRow {
        label: MailLabelRow {
            id: 3,
            ..Default::default()
        },
        ..row(Kind::SavedSearch, "saved-search:3")
    };
    app.rows.insert(1, search);
    app.draw();
    let opened = Rc::new(Cell::new(0));
    let id = Rc::clone(&opened);
    app.ui
        .global::<SavedSearchUi>()
        .on_open(move |search| id.set(search));
    app.press(Key::DownArrow);
    assert_eq!(app.at(), "saved-search:3");
    app.press(Key::Return);
    assert_eq!(opened.get(), 3);
    assert!(!app.ui.get_folders_open());
    assert_eq!(app.at(), list);

    // Closed without a choice, the drawer doesn't keep the keys' place.
    app.ui.set_folders_open(true);
    app.draw();
    app.tab_to_a_row();
    assert_eq!(app.ui.get_keys_place(), "folders");
    app.ui.set_folders_open(false);
    app.draw();
    assert_eq!(app.ui.get_keys_place(), "list");
}

/// A double click on a folder or label with others in it opens or closes it
/// once, whatever its single click does.
#[test]
fn a_double_click_opens_or_closes_a_row_once() {
    let app = App::new();
    // A folder that only holds others can't be opened itself.
    let mut holder = folder(3, 0, Some(false));
    holder.mailbox.is_selectable = false;
    let label = SidebarRow {
        label: MailLabelRow {
            id: 9,
            display_name: "Travel".into(),
            has_children: true,
            ..Default::default()
        },
        ..row(Kind::AccountLabel, "account-label:9")
    };
    app.rows.set_vec(vec![
        row(Kind::Account, "account:1"),
        folder(1, 0, None),
        folder(2, 0, Some(false)),
        holder,
        label,
    ]);
    // The app folds the row at once.
    let (rows, log) = (Rc::clone(&app.rows), Rc::clone(&app.done));
    app.ui.on_command(move |what| {
        for index in 0..rows.row_count() {
            let mut row = rows.row_data(index).unwrap();
            let name = match row.kind {
                Kind::Folder => format!("folder {}", row.mailbox.folder_id),
                _ => row.key.to_string(),
            };
            if let Some(state) = what.strip_prefix(&format!("{name} ")) {
                row.mailbox.expanded = state == "open";
                row.label.expanded = state == "open";
                rows.set_row_data(index, row);
            }
        }
        log.borrow_mut().push(what.to_string());
    });
    app.draw();
    let open = |index: usize| {
        let row = app.rows.row_data(index).unwrap();
        row.mailbox.expanded || row.label.expanded
    };
    let window = app.ui.window();
    let click = |index: usize, times: usize| {
        let (top, bottom) = app.shown(index).unwrap();
        let position = LogicalPosition::new(120.0, (top + bottom) / 2.0);
        let button = PointerEventButton::Left;
        // Longer than a double click has.
        app.now.set(app.now.get() + Duration::from_secs(2));
        window.dispatch_event(WindowEvent::PointerMoved { position });
        for _ in 0..times {
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            app.draw();
        }
        app.done()
    };

    // The single click is as it was.
    assert_eq!(click(2, 1), ["open Folder:2"]);
    assert!(!open(2));
    assert_eq!(click(3, 1), ["folder 3 open"]);
    assert_eq!(click(3, 1), ["folder 3 closed"]);
    assert_eq!(click(4, 1), ["open AccountLabel:9"]);

    assert_eq!(
        click(2, 2),
        ["open Folder:2", "open Folder:2", "folder 2 open"]
    );
    assert_eq!(click(2, 2).last().unwrap(), "folder 2 closed");
    assert_eq!(click(4, 2).last().unwrap(), "account-label:9 open");
    assert_eq!(click(4, 2).last().unwrap(), "account-label:9 closed");
    for opens in [true, false] {
        click(3, 2);
        assert_eq!(open(3), opens, "a double click counts once");
    }
    // One without others in it has nothing to open.
    assert_eq!(click(1, 2), ["open Folder:1", "open Folder:1"]);

    // What was searched for shows open whatever is folded.
    app.ui.set_query("folder".into());
    app.draw();
    assert_eq!(click(2, 2), ["open Folder:2", "open Folder:2"]);
}

/// The rows can move between the two clicks of a double click, as when an empty
/// mailbox leaves once another one opens. The second click then meets another
/// row, which stays as it is.
#[test]
fn a_double_click_folds_no_row_that_came_under_the_pointer() {
    let app = App::new();
    let window = app.ui.window();
    let still = Cell::new(false);
    let click_at = |x: f32, index: usize| {
        let (top, bottom) = app.shown(index).unwrap();
        let position = LogicalPosition::new(x, (top + bottom) / 2.0);
        let button = PointerEventButton::Left;
        if !still.get() {
            window.dispatch_event(WindowEvent::PointerMoved { position });
        }
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        app.draw();
    };
    let click = |index| click_at(120.0, index);
    let later = || app.now.set(app.now.get() + Duration::from_secs(2));
    // The one below was clicked before, but not just before.
    for (earlier, stays) in [
        (None, false),
        (Some(3), false),
        (None, true),
        (Some(3), true),
    ] {
        still.set(false);
        app.rows.set_vec(vec![
            row(Kind::Account, "account:1"),
            folder(1, 0, None),
            folder(2, 0, Some(false)),
            folder(3, 0, Some(false)),
        ]);
        app.draw();
        if let Some(index) = earlier {
            click(index);
        }
        later();
        app.done();
        click(2);
        app.rows.remove(1);
        app.draw();
        // The mouse may rest while the rows move.
        still.set(stays);
        click(2);
        assert_eq!(app.done(), ["open Folder:2", "open Folder:3"]);
        // Where it is now, a double click folds it.
        later();
        click(2);
        click(2);
        assert_eq!(app.done().last().unwrap(), "folder 3 open");
        later();
    }

    still.set(false);
    // The first click was on the arrow, and the second beside it.
    let (edge, end) = app
        .row(2, |row| {
            let mut around = row.parent_item(ParentItemTraversalMode::StopAtPopups);
            while let Some(item) = around {
                let arrow = item.visit_descendants(|item| {
                    let label = item.accessible_string_property(AccessibleStringProperty::Label);
                    if label.as_deref() == Some("Expand folder") {
                        let start = item.map_to_window(item.geometry().origin).x;
                        ControlFlow::Break((start, start + item.geometry().width()))
                    } else {
                        ControlFlow::Continue(())
                    }
                });
                if let Some(arrow) = arrow {
                    return arrow;
                }
                around = item.parent_item(ParentItemTraversalMode::StopAtPopups);
            }
            panic!("the row has an arrow");
        })
        .unwrap();
    assert!(edge < end);
    click_at(end - 2.0, 2);
    click_at(end + 2.0, 2);
    assert_eq!(app.done(), ["folder 3 open", "open Folder:3"]);
}

/// On a phone the first tap closes the drawer, and a second one that still
/// meets the row while the drawer slides away folds nothing.
#[test]
fn a_double_tap_folds_nothing_in_the_drawer() {
    let app = App::new();
    app.rows.set_vec(vec![folder(2, 0, Some(false))]);
    app.ui.global::<MotionSettings>().set_enabled(true);
    app.ui.set_compact(true);
    app.ui.window().set_size(slint::PhysicalSize::new(390, 700));
    app.ui.set_folders_open(true);
    for _ in 0..60 {
        app.draw();
    }
    let (top, bottom) = app.shown(0).unwrap();
    let position = LogicalPosition::new(120.0, (top + bottom) / 2.0);
    let button = PointerEventButton::Left;
    let window = app.ui.window();
    for _ in 0..2 {
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    assert_eq!(app.done(), ["open Folder:2", "open Folder:2"]);
    assert!(!app.ui.get_folders_open());
}

/// A click on a folder brings the keys to its list, also when nothing had them
/// or the message did (#1476).
#[test]
fn a_clicked_folder_brings_the_keys_to_its_list() {
    let app = App::new();
    let click = |index| {
        let (top, bottom) = app.shown(index).expect("the row shows");
        let position = LogicalPosition::new(100., (top + bottom) / 2.);
        let button = PointerEventButton::Left;
        let window = app.ui.window();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
        app.draw();
    };
    app.press(Key::F6);
    assert_eq!(app.ui.get_keys_place(), "message");
    click(6);
    assert_eq!(app.done(), ["open Folder:1"]);
    assert_eq!(app.ui.get_keys_place(), "list");
    // The window starts without the focus anywhere.
    let window = WindowInner::from_pub(app.ui.window());
    let focused = app.focused();
    window.set_focus_item(&focused, false, FocusReason::Programmatic);
    click(9);
    assert_eq!(app.done(), ["open Folder:4"]);
    app.focused();
    app.press("c");
    assert_eq!(app.ui.get_keys_place(), "list");
}
