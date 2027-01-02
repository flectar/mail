//! Drive real keyboard events through the mail components without a display.
use i_slint_core::accessibility::{
    AccessibilityAction, AccessibleStringProperty, accessible_descendents,
    accessible_focus_delegate_position, nearest_accessible_item,
};
use i_slint_core::input::{FocusReason, TouchPhase};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Model, ModelRc, Rgb8Pixel, VecModel};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { Palette } from "std-widgets.slint";
    import { EmailRow, MailListEntry, MailboxRole } from "../ui/models.slint";
    export { MailboxRole }
    export { SenderSearch } from "../ui/sender-search.slint";
    export { MailDragApi, MailAttachment, MailAttachments, MailListNavigation, MailNavigationTarget, EmailReader, MailLabelRow, ReaderItem } from "../ui/models.slint";
    export { AppTheme, MotionSettings } from "../ui/design-system.slint";
    export { MailLimits, MailLimitsUi } from "../ui/mail-limits.slint";
    export { LabelKey, Shortcut, Shortcuts } from "../ui/shortcuts.slint";
    export { DigitKey, LabelKeys } from "../ui/label-keys.slint";
    export { KeyChord, KeyboardKeys } from "../ui/components/kbd.slint";
    export { FormFocus } from "../ui/form-focus.slint";
    export { AppIcon } from "../ui/app-icon.slint";
    export { TabsUi } from "../ui/components/tabs-ui.slint";
    export { AfterRemoval } from "../ui/after-removal.slint";
    export { WholeListUi } from "../ui/whole-list.slint";
    import { AppTheme } from "../ui/design-system.slint";
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { ReaderUi, ReaderWindows } from "../ui/reader-ui.slint";
    export { ReaderUi, ReaderWindows }
    export { LocalMailUi } from "../ui/local-mail.slint";
    export { QuickReply } from "../ui/quick-reply.slint";
    import { Notice } from "../ui/notice.slint";
    export { Notice }
    import { NoticeToast } from "../ui/components/notice-toast.slint";

    export component MailKeyboardHarness inherits Window {
        preferred-width: 500px;
        preferred-height: 400px;
        in-out property <[EmailRow]> emails;
        in-out property <[MailListEntry]> entries;
        in-out property <bool> preview: true;
        in-out property <bool> dark: false;
        in-out property <bool> more: false;
        in-out property <string> scope: "Inbox";
        in property <string> scope_title;
        in property <MailboxRole> role;
        in-out property <int> checked-count: 0;
        in-out property <bool> compact: false;
        out property <int> cursor: list.keyboard-email-id;
        out property <length> scroll-y: list.scroll-y;
        out property <bool> focused: list.keyboard-focused;
        callback selected(int);
        callback opened(int);
        callback checked(int, bool);
        callback all-checked(bool);
        callback ranged(int, int, int);
        callback page-requested();
        callback searched(string);
        callback dropped(data-transfer);
        callback toggled(int);
        callback acted(int, string);
        public function focus-list() { list.focus-list(true); }
        init => { Palette.color-scheme = ColorScheme.light; }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        list := MailListPane {
            width: parent.width;
            height: parent.height;
            emails: root.emails;
            list_entries: root.entries;
            preview-on-navigation: root.preview;
            selected_scope: root.scope;
            scope_title: root.scope_title;
            scope_role: root.role;
            can_load_more: root.more;
            selection-count: root.checked-count;
            compact: root.compact;
            navigation-height: root.compact ? 80px : 0px;
            surface: AppTheme.surface;
            heading: AppTheme.heading;
            body-text: AppTheme.body;
            secondary-text: AppTheme.secondary;
            muted-text: AppTheme.muted;
            faint-text: AppTheme.faint;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            selected-row: AppTheme.selected-row;
            control-bg: AppTheme.control-bg;
            avatar-bg: AppTheme.avatar-bg;
            avatar-selected-bg: AppTheme.avatar-selected-bg;
            select_email(id) => { root.selected(id); }
            open_email(id) => { root.opened(id); }
            set_email_checked(id, value) => { root.checked(id, value); }
            set_all_emails_checked(value) => { root.all-checked(value); }
            check_email_range(anchor, target, previous) => { root.ranged(anchor, target, previous); }
            load_more => { root.page-requested(); }
            search_changed(query) => { root.searched(query); }
            toggle_thread_expanded(id) => { root.toggled(id); }
            message_action_for_email(id, action) => { root.acted(id, action); }
        }
        // Takes what is dragged from the list.
        DropArea {
            can-drop(event) => { return DragAction.move; }
            dropped(event) => {
                root.dropped(event.data);
                return DragAction.move;
            }
        }
    }

    export component MailViewKeyboardHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 600px;
        in-out property <[EmailRow]> emails;
        in-out property <[MailListEntry]> entries;
        in-out property <string> layout-mode: "default";
        in-out property <bool> compact: false;
        in property <bool> dark: false;
        in-out property <bool> text-mode <=> ReaderUi.text_mode;
        in-out property <bool> source-mode <=> ReaderUi.source_mode;
        in-out property <int> checked-count: 0;
        in-out property <bool> draft: false;
        in-out property <bool> reader-empty: false;
        in-out property <bool> replacing: false;
        in-out property <string> query;
        in-out property <string> page <=> view.compact-page;
        // A message is written over the mail.
        in property <bool> covered;
        in-out property <string> written;
        private property <bool> writing;
        public function write() { root.writing = true; text.focus(); }
        changed covered => { if !root.covered { root.writing = false; } }
        out property <bool> list-ring: view.list-focus-visible;
        in property <int> list-row-below: -1;
        in property <int> list-row-above: -1;
        in property <int> list-shown;
        // A message being written over the page.
        out property <string> written-above: above.text;
        public function write-above() { above.focus(); }
        // Where the keys went last.
        out property <string> keys-place: view.keys-place;
        callback selected(int);
        callback closed();
        callback acted(int, string);
        callback acted-on-open(string);
        callback acted-on-checked(string);
        callback ranged(int, int, int);
        callback composed();
        callback composed-from(string);
        callback searched(string);
        callback checked-mail();
        callback checked-all-mail();
        callback open_message_in_browser();
        in property <bool> browser-supported: true;
        init => {
            Palette.color-scheme = ColorScheme.light;
            ReaderUi.selected_sender = "Navigation sender";
            ReaderUi.selected_subject = "Keyboard navigation test";
            ReaderUi.selected_plain_text = "A fictional message for keyboard testing.";
            ReaderUi.selected_is_draft = root.draft;
        }
        changed dark => { Palette.color-scheme = root.dark ? ColorScheme.dark : ColorScheme.light; }
        changed draft => { ReaderUi.selected_is_draft = root.draft; }
        public function focus-list() { view.focus-list(true); }
        view := MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            emails: root.emails;
            list_entries: root.entries;
            layout-mode: root.layout-mode;
            compact: root.compact;
            covered: root.covered;
            search_query <=> root.query;
            selection-count: root.checked-count;
            has_selected: !root.reader-empty;
            list-row-below: root.list-row-below;
            list-row-above: root.list-row-above;
            list-shown: root.list-shown;
            replacing: root.replacing;
            surface: AppTheme.surface;
            surface-raised: AppTheme.surface-raised;
            sidebar-bg: AppTheme.sidebar-bg;
            heading: AppTheme.heading;
            title-color: AppTheme.heading;
            body-text: AppTheme.body;
            secondary-text: AppTheme.secondary;
            muted-text: AppTheme.muted;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            selected-row: AppTheme.selected-row;
            control-bg: AppTheme.control-bg;
            select_email(id) => { root.selected(id); }
            close_preview => { root.closed(); }
            message_action_for_email(id, action) => { root.acted(id, action); }
            message_action(action) => { root.acted-on-open(action); }
            check_email_range(anchor, target, previous) => { root.ranged(anchor, target, previous); }
            bulk_message_action(action) => { root.acted-on-checked(action); }
            open_compose => { root.composed(); }
            compose_message_action(action) => { root.composed-from(action); }
            search_changed(query) => { root.searched(query); }
            check_mail_in_view => { root.checked-mail(); }
            sync_mail => { root.checked-all-mail(); }
            browser_supported: root.browser-supported;
            open_message_in_browser => { root.open_message_in_browser(); }
        }
        if root.covered : Rectangle {
            background: AppTheme.surface;
        }
        text := TextInput { visible: root.covered || root.writing; x: 0px; y: 0px; width: 100px; height: 20px; text <=> root.written; }
        if Notice.shown : NoticeToast {
            text: "Conversation archived";
            y: parent.height - self.height - 20px;
            width: 400px;
        }
        above := TextInput { x: 0px; y: 0px; width: 100px; height: 20px; }
    }

    // The app makes a new mail view when it comes back to mail.
    export component NewMailViewHarness inherits Window {
        in property <[MailListEntry]> entries;
        in property <bool> mail;
        in property <bool> compact;
        in-out property <string> page: "list";
        if root.mail : MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            compact: root.compact;
            compact-page <=> root.page;
            list_entries: root.entries;
            has_selected: true;
        }
    }
}

// Compile the production resolver against this harness's generated UI types.
#[path = "../src/mail_navigation.rs"]
mod mail_navigation;

#[path = "../src/form_focus.rs"]
mod form_focus;

#[path = "../src/input_method.rs"]
#[allow(dead_code, unused_imports)]
mod input_method;

#[path = "../src/keyboard_keys.rs"]
mod keyboard_keys;

struct Headless(Rc<MinimalSoftwareWindow>);
impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn message(id: i32) -> MailListEntry {
    MailListEntry {
        email_index: id - 1,
        email: EmailRow {
            id,
            sender: format!("Sender {id}").into(),
            subject: format!("Message {id}").into(),
            account: "Keyboard test".into(),
            initials: "KT".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn header(key: &str) -> MailListEntry {
    MailListEntry {
        is_header: true,
        group_key: key.into(),
        group_kind: "today".into(),
        expanded: true,
        email_index: -1,
        ..Default::default()
    }
}

#[test]
fn targets_follow_visible_message_order_and_identity() {
    let mut selected = message(7);
    selected.email.selected = true;
    let entries = ModelRc::new(VecModel::from(vec![
        header("today"),
        selected,
        header("earlier"),
        message(3),
        message(20),
    ]));
    let next = mail_navigation::target(entries.clone(), 7, "next".into(), 1);
    assert_eq!(next.id, 3, "skip group headers");
    assert_eq!(next.entry_index, 3);
    let previous = mail_navigation::target(entries.clone(), 3, "previous".into(), 1);
    assert_eq!(previous.id, 7);
    assert_eq!(
        mail_navigation::target(entries.clone(), 999, "next".into(), 1).id,
        3,
        "fall back to the selected message after the cursor disappears"
    );
    assert_eq!(
        mail_navigation::target(entries.clone(), 3, "first".into(), 1).id,
        7
    );
    assert_eq!(
        mail_navigation::target(entries.clone(), 7, "last".into(), 1).id,
        20
    );
    assert_eq!(
        mail_navigation::target(entries.clone(), 7, "next".into(), 50).id,
        20
    );
    assert_eq!(
        mail_navigation::target(entries.clone(), 20, "previous".into(), 50).id,
        7
    );
    assert_eq!(
        mail_navigation::target(entries, 7, "previous".into(), 1).id,
        7
    );
    assert_eq!(
        mail_navigation::target(ModelRc::default(), 7, "next".into(), 1).id,
        -1
    );
}

fn key(window: &slint::Window, key: impl Into<slint::SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn render(window: &Rc<MinimalSoftwareWindow>, width: usize, height: usize, name: &str) {
    slint::platform::update_timers_and_animations();
    window.request_redraw();
    let mut pixels = vec![Rgb8Pixel::default(); width * height];
    window.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, width);
    });
    if let Some(directory) = std::env::var_os("FLECTAR_KEYBOARD_SCREENSHOT_DIR") {
        let directory = std::path::PathBuf::from(directory);
        std::fs::create_dir_all(&directory).unwrap();
        let bytes = pixels
            .iter()
            .flat_map(|p| [p.r, p.g, p.b])
            .collect::<Vec<_>>();
        image::save_buffer(
            directory.join(format!("{name}.png")),
            &bytes,
            width as u32,
            height as u32,
            image::ColorType::Rgb8,
        )
        .unwrap();
    }
}

/// What a screen reader is told has the focus, found the way the desktop
/// builds find it.
fn told(window: &slint::Window) -> String {
    let focused = WindowInner::from_pub(window)
        .focus_item
        .borrow()
        .upgrade()
        .expect("something has the focus");
    let around = nearest_accessible_item(focused);
    accessible_focus_delegate_position(&around)
        .and_then(|position| accessible_descendents(&around).nth(position))
        .unwrap_or(around)
        .accessible_string_property(AccessibleStringProperty::Label)
        .unwrap_or_default()
        .into()
}

#[test]
fn a_screen_reader_is_told_the_message_the_keys_reach() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 400));
    ui.set_scope_title("Inbox".into());
    // The closed group holds the messages 3 to 5, which have no rows.
    let mut closed = header("yesterday");
    closed.expanded = false;
    closed.group_count = 3;
    let mut rows = vec![header("today"), message(1), message(2), closed];
    rows.push(header("last-week"));
    rows.extend((6..=30).map(message));
    let entries = Rc::new(VecModel::from(rows));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=30).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    ui.set_entries(entries.clone().into());
    ui.show().unwrap();
    render(&window, 500, 400, "told-first");

    let row = |id| format!("Sender {id}, Message {id}, Keyboard test");
    ui.invoke_focus_list();
    render(&window, 500, 400, "told-first");
    assert_eq!(told(ui.window()), row(1));
    for id in [2, 6, 7] {
        key(ui.window(), Key::DownArrow);
        render(&window, 500, 400, "told-next");
        assert_eq!(told(ui.window()), row(id));
    }
    // New mail comes in above, which moves the row but not the cursor.
    entries.insert(1, message(99));
    for row in 2..entries.row_count() {
        let mut entry = entries.row_data(row).unwrap();
        if !entry.is_header {
            entry.email_index += 1;
            entries.set_row_data(row, entry);
        }
    }
    let mut new = entries.row_data(1).unwrap();
    new.email_index = 0;
    entries.set_row_data(1, new);
    render(&window, 500, 400, "told-moved");
    assert_eq!(told(ui.window()), row(7));
    key(ui.window(), Key::End);
    render(&window, 500, 400, "told-last");
    assert_eq!(told(ui.window()), row(30));

    // Without a message there is only the list to name.
    entries.set_vec(Vec::new());
    ui.set_emails(ModelRc::default());
    render(&window, 500, 400, "told-empty");
    assert_eq!(told(ui.window()), "Inbox");
    // Undo brings the cursor's message back, without a key.
    let mut back = message(30);
    back.email_index = 0;
    ui.set_emails(ModelRc::new(VecModel::from(vec![back.email.clone()])));
    entries.push(back);
    render(&window, 500, 400, "told-back");
    assert_eq!(told(ui.window()), row(30));
}

#[test]
fn keyboard_navigation_keeps_focus_scrolls_and_respects_text_inputs() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 400));
    let mut projection = vec![header("today")];
    projection.extend((1..=30).map(message));
    let entries = Rc::new(VecModel::from(projection));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=30).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    ui.set_entries(entries.clone().into());
    let selected = Rc::new(Cell::new(-1));
    let opened = Rc::new(Cell::new(-1));
    let checked = Rc::new(Cell::new((-1, false)));
    let pages = Rc::new(Cell::new(0));
    let count = selected.clone();
    ui.on_selected(move |id| count.set(id));
    let count = opened.clone();
    ui.on_opened(move |id| count.set(id));
    let count = checked.clone();
    ui.on_checked(move |id, value| count.set((id, value)));
    let count = pages.clone();
    ui.on_page_requested(move || count.set(count.get() + 1));
    let searched = Rc::new(RefCell::new(String::new()));
    let query = searched.clone();
    ui.on_searched(move |text| *query.borrow_mut() = text.into());
    ui.show().unwrap();
    render(&window, 500, 400, "initial");
    ui.invoke_focus_list();
    assert_eq!(ui.get_cursor(), 1);
    key(ui.window(), Key::Tab);
    assert!(!ui.get_focused(), "Tab reaches the date-group control");
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    key(ui.window(), Key::Tab);
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    assert!(
        ui.get_focused(),
        "Shift+Tab returns to the list keyboard target"
    );
    key(ui.window(), Key::DownArrow);
    assert_eq!(selected.get(), 2);
    assert!(ui.get_focused());
    key(ui.window(), Key::UpArrow);
    assert_eq!(selected.get(), 1);
    key(ui.window(), Key::PageDown);
    assert!(ui.get_cursor() > 2);
    key(ui.window(), Key::PageUp);
    assert_eq!(ui.get_cursor(), 1);
    ui.set_more(true);
    key(ui.window(), Key::End);
    // The list asks for a page a moment later, once it has laid out its rows.
    std::thread::sleep(std::time::Duration::from_millis(2));
    render(&window, 500, 400, "last-message");
    assert_eq!(ui.get_cursor(), 30);
    assert!(
        ui.get_scroll_y() < -2000.0,
        "End must reveal a virtualized row"
    );
    assert_eq!(
        pages.get(),
        1,
        "keyboard scrolling participates in pagination"
    );
    key(ui.window(), Key::Home);
    render(&window, 500, 400, "keyboard-light");
    assert_eq!(ui.get_cursor(), 1);
    assert!(ui.get_scroll_y() >= -40.0);
    key(ui.window(), Key::Space);
    assert_eq!(checked.get(), (1, true));
    let mut first = entries.row_data(1).unwrap();
    first.email.checked = true;
    entries.set_row_data(1, first);
    key(ui.window(), Key::Space);
    assert_eq!(checked.get(), (1, false));
    key(ui.window(), Key::Return);
    assert_eq!(opened.get(), 1);

    ui.set_preview(false);
    selected.set(-1);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    key(ui.window(), Key::DownArrow);
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    assert_eq!(
        ui.get_cursor(),
        1,
        "modified navigation is not a mail action"
    );
    key(ui.window(), Key::DownArrow);
    assert_eq!(ui.get_cursor(), 2);
    assert_eq!(
        selected.get(),
        -1,
        "minimal navigation waits for Enter to open"
    );
    let mut inserted = message(99);
    inserted.email_index = 0;
    entries.insert(1, inserted);
    key(ui.window(), Key::DownArrow);
    assert_eq!(
        ui.get_cursor(),
        3,
        "new mail must not move the cursor by index"
    );
    ui.set_dark(true);
    render(&window, 500, 400, "keyboard-dark");

    // A pointer-selected message remains the starting point for keyboard use.
    let row = row_text(ui.window(), 2);
    press(ui.window(), row, PointerEventButton::Left);
    assert_eq!(ui.get_cursor(), 2);
    key(ui.window(), Key::DownArrow);
    assert_eq!(ui.get_cursor(), 3);

    let position = slint::LogicalPosition::new(150.0, 32.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    assert!(
        !ui.get_focused(),
        "clicking search moves focus out of the list"
    );
    let mail_actions = (selected.get(), opened.get(), checked.get());
    key(ui.window(), "x");
    assert_eq!(searched.borrow().as_str(), "x");
    // The new query starts the list over, as the app's search results do.
    let cursor = ui.get_cursor();
    key(ui.window(), Key::Home);
    key(ui.window(), Key::DownArrow);
    key(ui.window(), Key::Return);
    assert_eq!(
        ui.get_cursor(),
        cursor,
        "search navigation must not move the mail cursor"
    );
    assert_eq!(
        (selected.get(), opened.get(), checked.get()),
        mail_actions,
        "keys typed in search are not mail actions"
    );
    key(ui.window(), Key::Tab);
    assert!(!ui.get_focused(), "Tab follows the toolbar controls");

    ui.invoke_focus_list();
    ui.set_scope("Archive".into());
    entries.set_vec(Vec::new());
    key(ui.window(), Key::DownArrow);
    key(ui.window(), Key::Space);
    key(ui.window(), Key::Return);
    assert_eq!(ui.get_cursor(), -1, "empty folders have no keyboard target");
    ui.hide().unwrap();

    let workspace = MailViewKeyboardHarness::new().unwrap();
    workspace
        .global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    workspace.global::<MotionSettings>().set_enabled(false);
    workspace
        .window()
        .set_size(slint::PhysicalSize::new(1200, 600));
    workspace.set_emails(ModelRc::new(VecModel::from(vec![
        message(1).email,
        message(2).email,
    ])));
    workspace.set_entries(ModelRc::new(VecModel::from(vec![message(1), message(2)])));
    let selected = Rc::new(Cell::new(-1));
    let count = selected.clone();
    workspace.on_selected(move |id| count.set(id));
    let closed = Rc::new(Cell::new(0));
    let count = closed.clone();
    workspace.on_closed(move || count.set(count.get() + 1));
    workspace.show().unwrap();
    render(&window, 1200, 600, "workspace");
    assert!(
        !workspace.get_list_ring(),
        "opening the mail view focuses the list without an outline"
    );
    key(workspace.window(), Key::DownArrow);
    assert!(
        workspace.get_list_ring(),
        "keyboard use reveals the outline"
    );
    workspace.invoke_focus_list();
    key(workspace.window(), Key::Return);
    selected.set(-1);
    key(workspace.window(), Key::DownArrow);
    assert_eq!(selected.get(), -1, "Enter transfers focus to the reader");
    key(workspace.window(), Key::F6);
    assert!(workspace.get_list_ring(), "F6 shows where focus landed");
    key(workspace.window(), Key::DownArrow);
    assert_eq!(selected.get(), 2, "F6 restores message-list navigation");
    workspace.set_layout_mode("minimal".into());
    render(&window, 1200, 600, "workspace-minimal");
    assert!(
        !workspace.get_list_ring(),
        "layout changes restore list focus without an outline"
    );
    selected.set(-1);
    key(workspace.window(), Key::DownArrow);
    assert_eq!(workspace.get_page(), "list");
    assert_eq!(selected.get(), -1);
    key(workspace.window(), Key::Return);
    assert_eq!(selected.get(), 2);
    assert_eq!(workspace.get_page(), "message");
    key(workspace.window(), Key::Escape);
    assert_eq!(workspace.get_page(), "list");
    key(workspace.window(), Key::UpArrow);
    key(workspace.window(), Key::Return);
    assert_eq!(selected.get(), 1, "Escape restores usable list focus");

    key(workspace.window(), Key::Escape);
    workspace.set_layout_mode("default".into());

    for (text_mode, source_mode) in [(true, false), (false, true)] {
        workspace.set_text_mode(text_mode);
        workspace.set_source_mode(source_mode);
        workspace.invoke_focus_list();
        key(workspace.window(), Key::Return);
        selected.set(-1);
        key(workspace.window(), Key::DownArrow);
        assert_eq!(selected.get(), -1, "alternate message views retain focus");
        key(workspace.window(), Key::F6);
        key(workspace.window(), Key::UpArrow);
        assert_eq!(selected.get(), 1, "F6 returns from alternate message views");
        key(workspace.window(), Key::DownArrow);
    }
    workspace.set_text_mode(false);
    workspace.set_source_mode(false);
    workspace
        .global::<EmailReader>()
        .set_items(ModelRc::new(VecModel::from(
            (1..=40)
                .map(|index| ReaderItem {
                    name: format!("Fictional Reader paragraph {index}").into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>(),
        )));
    workspace.global::<EmailReader>().set_reader_mode(true);
    workspace.invoke_focus_list();
    key(workspace.window(), Key::Return);
    let close_count = closed.get();
    key(workspace.window(), Key::Return);
    assert_eq!(
        closed.get(),
        close_count,
        "Reader mode focuses content instead of the close button"
    );
    key(workspace.window(), Key::End);
    render(&window, 1200, 600, "workspace-reader-mode");
    key(workspace.window(), Key::F6);
    selected.set(-1);
    key(workspace.window(), Key::UpArrow);
    assert_eq!(selected.get(), 1, "F6 returns from Reader mode");
    key(workspace.window(), Key::DownArrow);
    workspace.global::<EmailReader>().set_reader_mode(false);
    workspace.set_compact(true);
    workspace
        .window()
        .set_size(slint::PhysicalSize::new(397, 600));
    render(&window, 397, 600, "workspace-compact");
    selected.set(-1);
    key(workspace.window(), Key::Return);
    assert_eq!(
        selected.get(),
        2,
        "resizing into compact mode preserves navigation"
    );
    assert_eq!(workspace.get_page(), "message");
    key(workspace.window(), Key::Escape);
    workspace.set_compact(false);
    workspace
        .window()
        .set_size(slint::PhysicalSize::new(1200, 600));
    render(&window, 1200, 600, "workspace-expanded");
    selected.set(-1);
    key(workspace.window(), Key::DownArrow);
    assert_eq!(
        selected.get(),
        2,
        "resizing back restores desktop navigation"
    );
    for (width, height, name) in [(390, 844, "phone"), (800, 1024, "tablet")] {
        workspace.set_compact(true);
        workspace
            .window()
            .set_size(slint::PhysicalSize::new(width, height));
        workspace.invoke_focus_list();
        for dark in [false, true] {
            workspace.set_dark(dark);
            render(
                &window,
                width as usize,
                height as usize,
                &format!("{name}-{}", if dark { "dark" } else { "light" }),
            );
        }
    }
}

/// Messages 1 to `count`, with a header before every fourth one.
fn sections(count: i32) -> Vec<MailListEntry> {
    (1..=count)
        .flat_map(|id| {
            let starts = (id % 4 == 1).then(|| header(&format!("section-{id}")));
            starts.into_iter().chain([message(id)])
        })
        .collect()
}

#[test]
fn the_cursor_stays_in_view_and_the_list_where_it_was_scrolled_to() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 700));
    let entries = Rc::new(VecModel::from(sections(40)));
    ui.set_entries(ModelRc::from(entries.clone()));
    let checks = log_checks(&ui);
    ui.show().unwrap();
    let frame = || render(&window, 500, 700, "sections");
    let leave_and_return = || {
        for active in [false, true] {
            ui.window()
                .dispatch_event(WindowEvent::WindowActiveChanged(active));
            frame();
        }
        assert!(ui.get_focused());
    };
    // A soft edge lies over the list where it goes on. On phones the bars and
    // the navigation lie over it.
    for (compact, header_height, edge, navigation) in
        [(false, 40.0, 40.0, 0.0), (true, 44.0, 0.0, 80.0)]
    {
        ui.set_compact(compact);
        ui.invoke_focus_list();
        key(ui.window(), Key::Home);
        frame();
        let first = shown(ui.window(), AccessibleStringProperty::Id, "mail-row-1");
        let top = first.map_to_window(first.geometry().origin).y - header_height;
        for (pressed, times) in [
            (Key::DownArrow, 39),
            (Key::UpArrow, 39),
            (Key::PageDown, 20),
            (Key::PageUp, 20),
            (Key::End, 1),
            (Key::Home, 1),
        ] {
            for _ in 0..times {
                let before = ui.get_cursor();
                key(ui.window(), pressed);
                frame();
                let cursor = ui.get_cursor();
                let above = if ui.get_scroll_y() < 0.0 { edge } else { 0.0 };
                // The last row brings its own room for the navigation.
                let below = if cursor < 40 { edge + navigation } else { 0.0 };
                whole_row(ui.window(), cursor, top + above, 700.0 - below);
                // A page goes on where the last one ended.
                if matches!(pressed, Key::PageDown | Key::PageUp) {
                    let next = before + (cursor - before).signum();
                    whole_row(ui.window(), next, top + above, 700.0 - below);
                }
            }
            let end = matches!(pressed, Key::DownArrow | Key::PageDown | Key::End);
            assert_eq!(ui.get_cursor(), if end { 40 } else { 1 });
        }
        // The first message brings the header above it.
        assert_eq!((ui.get_cursor(), ui.get_scroll_y()), (1, 0.0));

        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(250., 400.),
            delta_x: 0.,
            delta_y: -1500.,
        });
        frame();
        let place = ui.get_scroll_y();
        assert!(place < -1000.0);
        leave_and_return();
        assert_eq!((ui.get_cursor(), ui.get_scroll_y()), (1, place));
        key(ui.window(), Key::Tab);
        frame();
        chord(ui.window(), Key::Shift, Key::Backtab);
        frame();
        assert!(ui.get_focused());
        assert_eq!(ui.get_scroll_y(), 0.0, "Tab goes to the cursor's row");

        // When its message is gone, no other one takes the cursor. The keys
        // start at the first message then, whichever way they go.
        entries.remove(1);
        leave_and_return();
        assert_eq!(ui.get_cursor(), -1);
        chord(ui.window(), Key::Shift, Key::UpArrow);
        assert_eq!(ui.get_cursor(), 2);
        assert_eq!(checks.ranges.take(), [(2, 2, -1)]);
        entries.insert(1, message(1));
    }

    // A list too low for two rows shows the cursor's alone.
    ui.set_compact(false);
    let height = 220;
    ui.window().set_size(slint::PhysicalSize::new(500, height));
    for (pressed, times) in [(Key::Home, 1), (Key::DownArrow, 9), (Key::UpArrow, 8)] {
        for _ in 0..times {
            key(ui.window(), pressed);
            render(&window, 500, height as usize, "low");
            whole_row(ui.window(), ui.get_cursor(), 64.0, height as f32);
        }
    }

    // One with room for two or three shows it whole, wherever the list was
    // scrolled to.
    entries.set_vec((1..=12).map(message).collect::<Vec<_>>());
    for height in [280, 330, 380] {
        ui.window().set_size(slint::PhysicalSize::new(500, height));
        let frame = || render(&window, 500, height as usize, "low");
        for scrolled in [20.0, 50.0, 80.0] {
            for (pressed, next) in [(Key::DownArrow, 3), (Key::UpArrow, 1)] {
                key(ui.window(), Key::Home);
                frame();
                assert_eq!(ui.get_scroll_y(), 0.0);
                ui.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition::new(250., 200.),
                    delta_x: 0.,
                    delta_y: -scrolled,
                });
                frame();
                assert_eq!(ui.get_scroll_y(), -scrolled);
                let message = row_text(ui.window(), 2);
                press(ui.window(), message, PointerEventButton::Left);
                key(ui.window(), pressed);
                frame();
                assert_eq!(ui.get_cursor(), next);
                whole_row(ui.window(), next, 64.0, height as f32);
            }
        }
    }
}

#[test]
fn another_layout_keeps_the_lists_place_and_goes_to_the_open_message() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=60).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    let entries = Rc::new(VecModel::from(sections(60)));
    ui.set_entries(ModelRc::from(entries.clone()));
    let open = |id: i32, open: bool| {
        let row = entries.iter().position(|row| row.email.id == id).unwrap();
        let mut entry = entries.row_data(row).unwrap();
        entry.email.selected = open;
        entries.set_row_data(row, entry);
    };
    let selected = Rc::new(Cell::new(-1));
    let count = selected.clone();
    ui.on_selected(move |id| count.set(id));
    ui.show().unwrap();
    let settle = |name: &str| {
        render(&window, 1200, 600, name);
        // The list's place is noted before the next frame.
        render(&window, 1200, 600, name);
    };
    settle("layouts-wide");
    key(ui.window(), Key::DownArrow);
    key(ui.window(), Key::DownArrow);
    assert_eq!(selected.get(), 2);

    // Reading on opened a message further down, while the cursor stayed.
    open(23, true);
    ui.set_compact(true);
    settle("layouts-narrow");
    row_text(ui.window(), 23);
    key(ui.window(), Key::Return);
    assert_eq!(selected.get(), 23, "keys act on the open message");
    key(ui.window(), Key::Escape);
    open(23, false);

    // With nothing open, a list scrolled away from its cursor stays there.
    let scroll = || {
        ui.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(450., 300.),
            delta_x: 0.,
            delta_y: -1000.,
        });
    };
    scroll();
    settle("layouts-scrolled");
    let place = |id: i32| {
        let name = format!("mail-row-{id}");
        let row = find(ui.window(), AccessibleStringProperty::Id, &name)?;
        Some(row.map_to_window(row.geometry().origin).y)
    };
    assert_eq!(place(23), None);
    let id = (24..=60).find(|id| place(*id) > Some(100.)).unwrap();
    let narrow = place(id);
    ui.set_compact(false);
    settle("layouts-resized");
    let wide = place(id);
    assert!(wide.is_some(), "both layouts show the same messages");
    for (compact, y) in [(true, narrow), (false, wide)] {
        ui.set_compact(compact);
        settle("layouts-resized");
        assert_eq!(place(id), y);
    }

    // Minimal's rows are lower. The open message stays in view in both.
    open(35, true);
    for layout in ["minimal", "default", "minimal"] {
        ui.set_layout_mode(layout.into());
        settle(layout);
        row_text(ui.window(), 35);
    }
    open(35, false);

    // So does the cursor's message, whether a key or a click took it there.
    ui.set_layout_mode("minimal".into());
    settle("layouts-minimal");
    for clicked in [false, true] {
        key(ui.window(), Key::Home);
        settle("layouts-home");
        if clicked {
            let row = row_text(ui.window(), 9);
            press(ui.window(), row, PointerEventButton::Left);
            assert_eq!(ui.get_page(), "message");
            key(ui.window(), Key::Escape);
        } else {
            for _ in 1..9 {
                key(ui.window(), Key::DownArrow);
            }
        }
        settle("layouts-cursor");
        ui.set_compact(true);
        settle("layouts-cursor-narrow");
        whole_row(ui.window(), 9, 60.0, 520.0);
        ui.set_compact(false);
        settle("layouts-cursor-wide");
    }

    // Behind a message, the list goes to the one that was read last.
    key(ui.window(), Key::Return);
    assert_eq!(ui.get_page(), "message");
    open(25, true);
    ui.set_compact(true);
    settle("layouts-reading-narrow");
    assert_eq!(ui.get_page(), "message");
    open(25, false);
    key(ui.window(), Key::Escape);
    settle("layouts-read");
    whole_row(ui.window(), 25, 60.0, 520.0);
    key(ui.window(), Key::Return);
    assert_eq!(selected.get(), 25);
    key(ui.window(), Key::Escape);
    ui.set_compact(false);
    settle("layouts-read-wide");

    key(ui.window(), Key::DownArrow);
    scroll();
    settle("layouts-scrolled-on");
    ui.set_compact(true);
    settle("layouts-scrolled-on-narrow");
    assert_eq!(place(26), None, "the user scrolled on");

    // In a narrow window it is clear of the bars and the navigation as well.
    for id in [3, 20, 44, 59] {
        for layout in ["minimal", "default"] {
            ui.set_layout_mode(layout.into());
            ui.set_compact(false);
            settle("layouts-before");
            open(id, true);
            ui.set_compact(true);
            settle("layouts-bars");
            whole_row(ui.window(), id, 60.0, 520.0);
            open(id, false);
        }
    }
}

#[test]
fn a_new_mail_view_shows_the_open_message_in_its_list() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = NewMailViewHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    let mut entries = sections(60);
    let open = entries.iter_mut().find(|row| row.email.id == 40).unwrap();
    open.email.selected = true;
    ui.set_entries(ModelRc::new(VecModel::from(entries)));
    ui.show().unwrap();
    let settle = |name: &str| {
        for _ in 0..2 {
            render(&window, 1200, 600, name);
        }
    };
    settle("elsewhere");
    ui.set_mail(true);
    settle("new-mail-view");
    row_text(ui.window(), 40);

    // Back from the message a new view starts with, it's in the list as well.
    ui.set_mail(false);
    settle("elsewhere-again");
    ui.set_compact(true);
    ui.set_page("message".into());
    ui.set_mail(true);
    settle("new-behind-message");
    ui.set_page("list".into());
    settle("back-at-list");
    whole_row(ui.window(), 40, 60.0, 520.0);
}

#[test]
fn delete_spares_a_message_that_was_not_chosen() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_layout_mode("minimal".into());
    let entries = Rc::new(VecModel::from((1..=60).map(message).collect::<Vec<_>>()));
    ui.set_entries(ModelRc::from(entries.clone()));
    let acted = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let log = acted.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push((id, action.into())));
    ui.show().unwrap();
    let frame = || render(&window, 1200, 600, "deleted");
    frame();
    for _ in 0..40 {
        key(ui.window(), Key::DownArrow);
    }
    frame();
    key(ui.window(), Key::Return);
    frame();
    assert_eq!(ui.get_page(), "message");
    // The open message goes, and back at the list the first one is far up.
    entries.remove(39);
    key(ui.window(), Key::Escape);
    frame();
    assert_eq!(ui.get_page(), "list");
    row_text(ui.window(), 41);
    key(ui.window(), Key::Delete);
    assert!(acted.borrow().is_empty());
    // The keyboard starts at the first message again.
    key(ui.window(), Key::DownArrow);
    frame();
    row_text(ui.window(), 1);
    key(ui.window(), Key::Delete);
    assert_eq!(*acted.borrow(), [(1, "trash".to_owned())]);
}

fn chord(
    window: &slint::Window,
    modifier: slint::platform::Key,
    text: impl Into<slint::SharedString>,
) {
    window.dispatch_event(WindowEvent::KeyPressed {
        text: modifier.into(),
    });
    key(window, text);
    window.dispatch_event(WindowEvent::KeyReleased {
        text: modifier.into(),
    });
}

#[test]
fn mail_shortcuts_act_on_what_has_focus() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=3).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    ui.set_entries(ModelRc::new(VecModel::from(
        (1..=3).map(message).collect::<Vec<_>>(),
    )));
    let selected = Rc::new(Cell::new(-1));
    let count = selected.clone();
    ui.on_selected(move |id| count.set(id));
    let acted = Rc::new(std::cell::RefCell::new(Vec::<(i32, String)>::new()));
    let log = acted.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push((id, action.into())));
    let log = acted.clone();
    ui.on_acted_on_open(move |action| log.borrow_mut().push((0, action.into())));
    let log = acted.clone();
    ui.on_acted_on_checked(move |action| log.borrow_mut().push((-1, action.into())));
    let composed = Rc::new(Cell::new(0));
    let count = composed.clone();
    ui.on_composed(move || count.set(count.get() + 1));
    let searched = Rc::new(std::cell::RefCell::new(String::new()));
    let query = searched.clone();
    ui.on_searched(move |text| *query.borrow_mut() = text.into());
    let checks = Rc::new(RefCell::new(Vec::<&str>::new()));
    let log = checks.clone();
    ui.on_checked_mail(move || log.borrow_mut().push("in view"));
    let log = checks.clone();
    ui.on_checked_all_mail(move || log.borrow_mut().push("every account"));
    let checked = || std::mem::take(&mut *checks.borrow_mut());
    let take = || std::mem::take(&mut *acted.borrow_mut());
    ui.show().unwrap();
    ui.invoke_focus_list();

    // F5 checks the accounts in view for new mail and Shift+F5 every account,
    // as in Thunderbird. Neither acts on the list.
    key(ui.window(), Key::F5);
    chord(ui.window(), Key::Shift, Key::F5);
    assert_eq!(checked(), ["in view", "every account"]);
    assert!(take().is_empty());
    assert_eq!(selected.get(), -1);

    // The list acts on the cursor row and moves on, as after a toolbar action.
    key(ui.window(), "a");
    assert_eq!(take(), [(1, "archive".to_owned())]);
    assert_eq!(selected.get(), 2, "the next message opens");
    key(ui.window(), "j");
    assert_eq!(take(), [(2, "spam".to_owned())]);
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(3, "trash".to_owned())]);
    assert_eq!(selected.get(), 2, "the last row moves back instead");
    chord(ui.window(), Key::Shift, "A");
    assert!(take().is_empty(), "Shift+A is not Archive");

    // Mail with nothing to archive keeps the cursor, and that isn't refused.
    let refused = Rc::new(Cell::new(false));
    let told = refused.clone();
    ui.global::<MailLimitsUi>()
        .on_refused(move |_, _| told.set(true));
    archives_nothing(&ui, true);
    key(ui.window(), "a");
    assert!(take().is_empty());
    assert_eq!(selected.get(), 2);
    assert!(!refused.get());
    archives_nothing(&ui, false);

    put_in_trash(&ui, true);
    selected.set(-1);
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(2, "delete_permanently".to_owned())]);
    assert_eq!(selected.get(), -1, "the cursor waits for the confirmation");

    // Together with mail that isn't in Trash, checked rows go there.
    ui.set_checked_count(2);
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(-1, "trash".to_owned())]);
    let limits = ui.global::<MailLimitsUi>();
    limits.set_checked(MailLimits {
        deletes_for_good: true,
        ..Default::default()
    });
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(-1, "delete_permanently".to_owned())]);
    limits.set_checked(MailLimits::default());
    put_in_trash(&ui, false);

    key(ui.window(), "a");
    assert_eq!(
        take(),
        [(-1, "archive".to_owned())],
        "checked rows go together"
    );
    ui.set_checked_count(0);

    // In the reader they act on the open conversation, as its toolbar does.
    key(ui.window(), Key::Return);
    key(ui.window(), "j");
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(0, "spam".to_owned()), (0, "trash".to_owned())]);
    ui.set_draft(true);
    key(ui.window(), "a");
    assert!(take().is_empty(), "drafts cannot be archived");
    ui.set_draft(false);

    // Search takes focus from anywhere, and typing there is not a shortcut.
    key(ui.window(), "/");
    key(ui.window(), "a");
    assert_eq!(searched.borrow().as_str(), "a");
    assert!(take().is_empty());
    chord(ui.window(), Key::Control, "k");
    key(ui.window(), "b");
    assert_eq!(searched.borrow().as_str(), "b", "the query is selected");
    key(ui.window(), Key::Delete);
    assert!(take().is_empty(), "Delete edits the query");
    chord(ui.window(), Key::Control, "n");
    assert_eq!(composed.get(), 1);
    // A function key types nothing, so it works from the search field too.
    key(ui.window(), Key::F5);
    assert_eq!(checked(), ["in view"]);
    assert_eq!(searched.borrow().as_str(), "b");

    ui.set_layout_mode("minimal".into());
    slint::platform::update_timers_and_animations();
    ui.invoke_focus_list();
    key(ui.window(), Key::Return);
    assert_eq!(ui.get_page(), "message");
    chord(ui.window(), Key::Control, "k");
    assert_eq!(ui.get_page(), "list", "search returns to the list page");
    slint::platform::update_timers_and_animations();
    key(ui.window(), "c");
    assert_eq!(searched.borrow().as_str(), "c");
    assert_eq!(ui.get_query(), "c");
    // A query set from outside, like a restored tab's, replaces the text.
    ui.set_query("".into());
    key(ui.window(), "d");
    assert_eq!(searched.borrow().as_str(), "d");
}

/// On a phone the search is on another page than the message. It keeps the
/// cursor, though pages slide and the pointer still moves.
#[test]
fn search_from_a_message_on_a_phone_keeps_the_cursor() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(true);
    ui.window().set_size(slint::PhysicalSize::new(390, 800));
    ui.set_compact(true);
    ui.show().unwrap();
    render(&window, 390, 800, "search-phone");
    for word in ["a", "b"] {
        ui.set_page("message".into());
        ui.set_query("".into());
        // The message slides in.
        for _ in 0..2 {
            std::thread::sleep(std::time::Duration::from_millis(300));
            render(&window, 390, 800, "search-phone");
        }
        chord(ui.window(), Key::Control, "k");
        slint::platform::update_timers_and_animations();
        ui.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(200.0, 400.0),
        });
        key(ui.window(), word);
        assert_eq!(ui.get_page(), "list");
        assert_eq!(ui.get_query(), word);
    }
}

fn archives_nothing(ui: &MailViewKeyboardHarness, nothing: bool) {
    let entries = ui.get_entries();
    let entries = entries.iter().map(|mut entry| {
        entry.email.limits.archives_nothing = nothing;
        entry.email.limits.no_archive = nothing;
        entry
    });
    ui.set_entries(ModelRc::new(VecModel::from_iter(entries)));
}

/// Whether the listed mail is in Trash.
fn put_in_trash(ui: &MailViewKeyboardHarness, in_trash: bool) {
    let entries = ui.get_entries();
    let entries = entries.iter().map(|mut entry| {
        entry.email.limits.deletes_for_good = in_trash;
        entry
    });
    ui.set_entries(ModelRc::new(VecModel::from_iter(entries)));
}

/// A key that takes a row out of the list goes on as chosen in Settings
/// (#1272), before the app hears that the message left.
#[test]
fn a_key_on_a_row_goes_on_as_chosen() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    let mut entries = (1..=6).map(message).collect::<Vec<_>>();
    entries[4].email.unread = true;
    ui.set_emails(ModelRc::new(VecModel::from(
        entries
            .iter()
            .map(|row| row.email.clone())
            .collect::<Vec<_>>(),
    )));
    let entries = Rc::new(VecModel::from(entries));
    ui.set_entries(entries.clone().into());
    let done = Rc::new(RefCell::new(Vec::new()));
    let log = done.clone();
    ui.on_selected(move |id| log.borrow_mut().push(format!("open {id}")));
    let log = done.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push(format!("{action} {id}")));
    ui.show().unwrap();
    ui.invoke_focus_list();
    let archive = |choice: &str| {
        ui.global::<AfterRemoval>().set_choice(choice.into());
        key(ui.window(), "a");
        done.take()
    };

    assert_eq!(archive("next"), ["archive 1", "open 2"]);
    assert_eq!(archive("next"), ["archive 2", "open 3"]);
    assert_eq!(archive("previous"), ["archive 3", "open 2"]);
    assert_eq!(archive("nextUnread"), ["archive 2", "open 5"]);
    // No other one is unread.
    assert_eq!(archive("nextUnread"), ["archive 5", "open 6"]);
    // The cursor goes on, and nothing opens.
    assert_eq!(archive("list"), ["archive 6"]);
    assert_eq!(archive("list"), ["archive 5"]);
}

/// Once the open message has left and the list is back, the keys go to the
/// list whichever control of the reader had them. No key acts on a message
/// before one has shown the cursor there.
#[test]
fn the_list_takes_the_keys_of_a_message_that_left() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    form_focus::connect(&ui);
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<AfterRemoval>().set_choice("list".into());
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    let done = Rc::new(RefCell::new(Vec::new()));
    let log = done.clone();
    ui.on_selected(move |id| log.borrow_mut().push(format!("open {id}")));
    let log = done.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push(format!("{action} {id}")));
    let log = done.clone();
    ui.on_acted_on_open(move |action| log.borrow_mut().push(format!("{action} it")));
    ui.show().unwrap();
    // Message 3 of 6 is open, and the cursor on its row.
    let open = |compact: bool| {
        ui.set_compact(compact);
        ui.set_page("list".into());
        ui.set_entries(ModelRc::new(VecModel::from_iter((1..=6).map(message))));
        ui.set_reader_empty(false);
        slint::platform::update_timers_and_animations();
        ui.invoke_focus_list();
        for pressed in [Key::Home, Key::DownArrow, Key::DownArrow, Key::Return] {
            key(ui.window(), pressed);
        }
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_page() == "message", compact);
        done.take();
    };
    // As the app does once the message has left.
    let leave = || {
        let rows = [1, 2, 4, 5, 6].map(message);
        ui.set_entries(ModelRc::new(VecModel::from_iter(rows)));
        ui.set_reader_empty(true);
        ui.set_page("list".into());
        ui.set_list_row_below(4);
        ui.set_list_row_above(2);
        ui.set_list_shown(ui.get_list_shown() + 1);
        slint::platform::update_timers_and_animations();
    };
    let archive = || {
        let button = shown(
            ui.window(),
            AccessibleStringProperty::Label,
            "Archive message",
        );
        press(
            ui.window(),
            point_in(&button, 0.5),
            PointerEventButton::Left,
        );
        assert_eq!(done.take(), ["archive it"]);
    };

    for (pressed, opens) in [(Key::DownArrow, "open 4"), (Key::UpArrow, "open 2")] {
        // With its button, and from the message itself.
        for button in [true, false] {
            open(false);
            if button {
                archive();
            }
            leave();
            assert!(!ui.get_list_ring());
            for acts in [Key::Delete.into(), slint::SharedString::from("a")] {
                key(ui.window(), acts);
            }
            assert!(done.take().is_empty());
            key(ui.window(), pressed);
            assert!(ui.get_list_ring());
            assert_eq!(done.take(), [opens]);
            key(ui.window(), "a");
            assert_eq!(done.take(), [opens.replace("open", "archive")]);
        }
    }
    // Shift checks only the row that the cursor comes to.
    open(false);
    leave();
    let checked = Rc::new(RefCell::new(Vec::new()));
    let log = checked.clone();
    ui.on_ranged(move |anchor, target, _| log.borrow_mut().push((anchor, target)));
    holding(ui.window(), Key::Shift, || {
        key(ui.window(), Key::DownArrow);
    });
    assert_eq!(checked.take(), [(4, 4)]);

    // On a phone the list comes back, where the arrow keys open nothing.
    open(true);
    leave();
    key(ui.window(), Key::DownArrow);
    key(ui.window(), "a");
    assert_eq!(done.take(), ["archive 4"]);

    // Whoever types goes on typing.
    for compact in [false, true] {
        open(compact);
        ui.invoke_write_above();
        key(ui.window(), "x");
        leave();
        key(ui.window(), "y");
        assert!(ui.get_written_above().ends_with("xy"));
        assert!(done.take().is_empty());
    }
    open(false);
    chord(ui.window(), Key::Control, "k");
    key(ui.window(), "x");
    leave();
    key(ui.window(), "y");
    assert_eq!(ui.get_query(), "xy");
    // On a phone, somebody who goes back to the list gets it all the same.
    open(true);
    ui.set_page("list".into());
    slint::platform::update_timers_and_animations();
    key(ui.window(), Key::DownArrow);
    key(ui.window(), "a");
    assert_eq!(done.take(), ["archive 4"]);
}

/// A message that is about to go is no unread one to go on to.
#[test]
fn the_next_unread_message_is_one_that_stays() {
    let mut rows = (1..=6).map(message).collect::<Vec<_>>();
    for unread in [3, 5] {
        rows[unread - 1].email.unread = true;
    }
    let rows = ModelRc::new(VecModel::from(rows));
    let to = |leaving: &[i32]| {
        let after = "after:nextUnread".into();
        mail_navigation::target_among(rows.clone(), 2, after, 1, |id| leaving.contains(&id)).id
    };
    assert_eq!(to(&[]), 3);
    assert_eq!(to(&[3]), 5);
    assert_eq!(to(&[3, 5]), 3);
}

/// Mail that a shared mailbox's folder keeps stays under the cursor, and the
/// app says why nothing happened.
#[test]
fn keys_leave_mail_where_its_folder_keeps_it() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    let mut entries = (1..=2).map(message).collect::<Vec<_>>();
    entries[0].email.limits = MailLimits {
        no_archive: true,
        no_trash: true,
        ..Default::default()
    };
    ui.set_emails(ModelRc::new(VecModel::from(
        entries
            .iter()
            .map(|entry| entry.email.clone())
            .collect::<Vec<_>>(),
    )));
    ui.set_entries(ModelRc::new(VecModel::from(entries)));
    let selected = Rc::new(Cell::new(-1));
    let opened = selected.clone();
    ui.on_selected(move |id| opened.set(id));
    let acted = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let log = acted.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push((id, action.into())));
    let refused = Rc::new(Cell::new(0));
    let count = refused.clone();
    ui.global::<MailLimitsUi>()
        .on_refused(move |_, _| count.set(count.get() + 1));
    let take = || std::mem::take(&mut *acted.borrow_mut());
    ui.show().unwrap();
    ui.invoke_focus_list();

    key(ui.window(), "a");
    key(ui.window(), Key::Delete);
    assert!(take().is_empty());
    assert_eq!(refused.get(), 2);
    assert_eq!(selected.get(), -1, "the cursor stays on its row");
    // It may go to Spam, and from Trash it's for good, which this one allows.
    put_in_trash(&ui, true);
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(1, "delete_permanently".to_owned())]);
    put_in_trash(&ui, false);
    key(ui.window(), "j");
    assert_eq!(take(), [(1, "spam".to_owned())]);
    assert_eq!(selected.get(), 2);
    key(ui.window(), "a");
    assert_eq!(take(), [(2, "archive".to_owned())]);
    assert_eq!(refused.get(), 2);
}

/// A message opened from the keyboard gets the focus, also when it shows a
/// little later in a reader that was empty. While another list is about to
/// show, the rows of the last one can't be opened.
#[test]
fn an_opened_message_takes_the_focus_once_it_shows() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=3).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    ui.set_entries(ModelRc::new(VecModel::from(
        (1..=3).map(message).collect::<Vec<_>>(),
    )));
    let selected = Rc::new(RefCell::new(Vec::new()));
    let log = selected.clone();
    ui.on_selected(move |id| log.borrow_mut().push(id));
    // The row an action was for, or 0 for the open message.
    let acted = Rc::new(Cell::new(-1));
    let log = acted.clone();
    ui.on_acted(move |id, _| log.set(id));
    let log = acted.clone();
    ui.on_acted_on_open(move |_| log.set(0));
    ui.show().unwrap();
    let becomes = |empty: bool| {
        ui.set_reader_empty(empty);
        slint::platform::update_timers_and_animations();
    };

    // The message shows after Enter.
    becomes(true);
    ui.invoke_focus_list();
    key(ui.window(), Key::Return);
    assert_eq!(selected.take(), [1]);
    becomes(false);
    key(ui.window(), "a");
    assert_eq!(acted.replace(-1), 0, "the message has the focus");

    // Going on in the list before that leaves the focus there.
    becomes(true);
    ui.invoke_focus_list();
    key(ui.window(), Key::Return);
    key(ui.window(), Key::DownArrow);
    assert_eq!(selected.take(), [1, 2]);
    becomes(false);
    key(ui.window(), "a");
    assert_eq!(acted.replace(-1), 2, "the list has the focus");
    selected.take();

    // So does going to the search, with the keyboard or the pointer.
    for clicks in [false, true] {
        becomes(true);
        ui.invoke_focus_list();
        key(ui.window(), Key::Return);
        if clicks {
            let search = shown(ui.window(), AccessibleStringProperty::Label, "Search mail");
            press(
                ui.window(),
                point_in(&search, 0.5),
                PointerEventButton::Left,
            );
        } else {
            chord(ui.window(), Key::Control, "k");
        }
        becomes(false);
        key(ui.window(), "a");
        assert_eq!(ui.get_query(), "a", "the search has the focus");
        assert_eq!(acted.get(), -1);
        ui.set_query("".into());
        ui.invoke_focus_list();
        selected.take();
    }

    // The rows of the last list can't be opened, in either layout.
    ui.set_replacing(true);
    key(ui.window(), Key::Return);
    assert!(selected.take().is_empty());
    ui.set_layout_mode("minimal".into());
    slint::platform::update_timers_and_animations();
    ui.invoke_focus_list();
    key(ui.window(), Key::Return);
    assert!(selected.take().is_empty());
    assert_eq!(ui.get_page(), "list");
    ui.set_replacing(false);
    key(ui.window(), Key::Return);
    assert_eq!(selected.take().len(), 1);
    assert_eq!(ui.get_page(), "message");
}

#[test]
fn changed_keys_act_in_place_of_the_defaults() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=3).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    ui.set_entries(ModelRc::new(VecModel::from(
        (1..=3).map(message).collect::<Vec<_>>(),
    )));
    let acted = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let log = acted.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push((id, action.into())));
    let log = acted.clone();
    ui.on_acted_on_open(move |action| log.borrow_mut().push((0, action.into())));
    let searched = Rc::new(RefCell::new(String::new()));
    let query = searched.clone();
    ui.on_searched(move |text| *query.borrow_mut() = text.into());
    let take = || std::mem::take(&mut *acted.borrow_mut());
    ui.show().unwrap();
    ui.invoke_focus_list();

    // Settings gives each action its keys as a list, as Rust sets them.
    let list = |keys: &[(&[&str], bool)]| {
        ModelRc::new(VecModel::from(
            keys.iter()
                .map(|(parts, character)| Shortcut {
                    keys: slint::Keys::from_parts(parts.iter().copied()).unwrap(),
                    character: *character,
                })
                .collect::<Vec<_>>(),
        ))
    };
    let shortcuts = ui.global::<Shortcuts>();
    shortcuts.set_archive(list(&[(&["Alt", "e"], false), (&["e"], true)]));
    shortcuts.set_spam(list(&[]));

    // The old keys do nothing, and both new ones archive.
    key(ui.window(), "a");
    key(ui.window(), "j");
    assert!(take().is_empty());
    chord(ui.window(), Key::Alt, "e");
    assert_eq!(take(), [(1, "archive".to_owned())]);
    key(ui.window(), "e");
    assert_eq!(take(), [(2, "archive".to_owned())]);

    // A key of one character follows the Single-key switch, one with Alt
    // doesn't.
    shortcuts.set_single_keys(false);
    key(ui.window(), "e");
    assert!(take().is_empty());
    chord(ui.window(), Key::Alt, "e");
    assert_eq!(take(), [(3, "archive".to_owned())]);
    key(ui.window(), Key::Return);
    chord(ui.window(), Key::Alt, "e");
    assert_eq!(take(), [(0, "archive".to_owned())]);
    shortcuts.set_single_keys(true);

    // While search has the keyboard, the keys go to it.
    ui.invoke_focus_list();
    chord(ui.window(), Key::Control, "k");
    key(ui.window(), "e");
    assert_eq!(searched.borrow().as_str(), "e");
    chord(ui.window(), Key::Alt, "e");
    assert!(take().is_empty());
}

#[test]
fn a_key_given_to_open_in_browser_is_for_the_open_message() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_emails(ModelRc::new(VecModel::from(vec![message(1).email])));
    ui.set_entries(ModelRc::new(VecModel::from(vec![message(1)])));
    let browsed = Rc::new(Cell::new(0));
    let count = browsed.clone();
    ui.on_open_message_in_browser(move || count.set(count.get() + 1));
    ui.show().unwrap();
    ui.invoke_focus_list();
    let press = || {
        chord(ui.window(), Key::Alt, "b");
        browsed.take()
    };

    // It comes without a key.
    let shortcuts = ui.global::<Shortcuts>();
    assert_eq!(shortcuts.get_open_in_browser().row_count(), 0);
    assert_eq!(press(), 0);

    shortcuts.set_open_in_browser(ModelRc::new(VecModel::from(vec![Shortcut {
        keys: slint::Keys::from_parts(["Alt", "b"]).unwrap(),
        character: false,
    }])));
    for place in ["the list", "the message"] {
        assert_eq!(press(), 1, "from {place}");
        // A draft has no such command, and neither does a phone.
        ui.set_draft(true);
        assert_eq!(press(), 0, "a draft, from {place}");
        ui.set_draft(false);
        ui.set_browser_supported(false);
        assert_eq!(press(), 0, "on a phone, from {place}");
        ui.set_browser_supported(true);
        key(ui.window(), Key::Return);
    }
    ui.invoke_focus_list();
    ui.set_reader_empty(true);
    assert_eq!(press(), 0, "with no message open");
}

#[test]
fn number_keys_label_what_has_focus() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    ui.set_emails(ModelRc::new(VecModel::from(
        (1..=3).map(|id| message(id).email).collect::<Vec<_>>(),
    )));
    ui.set_entries(ModelRc::new(VecModel::from(
        (1..=3).map(message).collect::<Vec<_>>(),
    )));
    // Each key pressed, with the row it is for: -1 for the checked rows and
    // 0 for the open conversation.
    let pressed = Rc::new(RefCell::new(Vec::<(i32, i32)>::new()));
    let keys = ui.global::<LabelKeys>();
    let log = pressed.clone();
    keys.on_press(move |number, row| log.borrow_mut().push((number, row)));
    let log = pressed.clone();
    keys.on_press_shown(move |number| log.borrow_mut().push((number, 0)));
    let searched = Rc::new(RefCell::new(String::new()));
    let query = searched.clone();
    ui.on_searched(move |text| *query.borrow_mut() = text.into());
    let take = || std::mem::take(&mut *pressed.borrow_mut());
    ui.show().unwrap();
    ui.invoke_focus_list();

    key(ui.window(), "1");
    key(ui.window(), Key::DownArrow);
    key(ui.window(), "9");
    key(ui.window(), "0");
    assert_eq!(take(), [(1, 1), (9, 2), (0, 2)]);

    ui.set_checked_count(2);
    key(ui.window(), "3");
    assert_eq!(take(), [(3, -1)]);
    ui.set_checked_count(0);

    // In the reader they are for its conversation.
    key(ui.window(), Key::Return);
    key(ui.window(), "2");
    assert_eq!(take(), [(2, 0)]);

    // They type a character, so they follow the Single-key switch and go to
    // the search field while it has the keyboard.
    ui.global::<Shortcuts>().set_single_keys(false);
    key(ui.window(), "2");
    assert!(take().is_empty());
    ui.global::<Shortcuts>().set_single_keys(true);
    ui.invoke_focus_list();
    chord(ui.window(), Key::Control, "k");
    key(ui.window(), "2");
    assert_eq!(searched.borrow().as_str(), "2");
    assert!(take().is_empty());

    // A French keyboard types & on the key of 1.
    keys.on_digit_key(|text| DigitKey {
        found: text == "&",
        number: 1,
    });
    let numbers = || take().iter().map(|(number, _)| *number).collect::<Vec<_>>();
    key(ui.window(), "&");
    assert_eq!(searched.borrow().as_str(), "2&");
    ui.invoke_focus_list();
    key(ui.window(), "&");
    key(ui.window(), "(");
    assert_eq!(numbers(), [1]);
    key(ui.window(), Key::Return);
    key(ui.window(), "&");
    assert_eq!(take(), [(1, 0)]);
    ui.global::<Shortcuts>().set_single_keys(false);
    key(ui.window(), "&");
    ui.invoke_focus_list();
    key(ui.window(), "&");
    assert!(take().is_empty());
    ui.global::<Shortcuts>().set_single_keys(true);

    // Settings can give a label another key, and take a key away.
    let changed = LabelKey {
        number: 2,
        shortcut: Shortcut {
            keys: slint::Keys::from_parts(["w"]).unwrap(),
            character: true,
        },
    };
    ui.global::<Shortcuts>()
        .set_label_keys(ModelRc::new(VecModel::from(vec![changed])));
    ui.invoke_focus_list();
    key(ui.window(), "2");
    key(ui.window(), "w");
    assert_eq!(numbers(), [2]);
}

#[test]
fn the_label_menu_shows_each_labels_key_as_a_shortcut() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<KeyboardKeys>().on_chord(keyboard_keys::chord);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    let row = |name: &str, place| MailLabelRow {
        name: name.into(),
        place,
        ..Default::default()
    };
    ui.global::<ReaderUi>()
        .set_mail_label_results(ModelRc::new(VecModel::from(vec![
            row("Family", 1),
            row("Travel", 2),
            row("Receipts", 0),
        ])));
    ui.show().unwrap();
    render(&window, 1200, 600, "label-menu");
    shown(
        ui.window(),
        AccessibleStringProperty::Id,
        "message-label-button",
    )
    .accessible_action(&AccessibilityAction::Default);
    render(&window, 1200, 600, "label-menu");

    // What screen readers say after each label's name, which is the key the
    // menu draws. A narrow window has a card in the menu's place.
    let described = || {
        render(&window, 1200, 600, "label-menu");
        let inner = WindowInner::from_pub(ui.window());
        let popups = inner.active_popups();
        let menu = ItemRc::new_root(match popups.last() {
            Some(popup) => popup.component.clone(),
            None => inner.component(),
        });
        ["Family", "Travel", "Receipts"]
            .map(|name| {
                let found = menu.visit_descendants(|item| {
                    if item
                        .accessible_string_property(AccessibleStringProperty::Checkable)
                        .is_some()
                        && item
                            .accessible_string_property(AccessibleStringProperty::Label)
                            .as_deref()
                            == Some(name)
                    {
                        std::ops::ControlFlow::Break(item.clone())
                    } else {
                        std::ops::ControlFlow::Continue(())
                    }
                });
                found.unwrap_or_else(|| panic!("no {name} in the menu"))
            })
            .map(|row| {
                row.accessible_string_property(AccessibleStringProperty::Description)
                    .unwrap_or_default()
                    .to_string()
            })
    };
    let keys = ["Keyboard shortcut, 1", "Keyboard shortcut, 2", ""];
    assert_eq!(described(), keys);

    // Phones and tablets don't show them.
    let system = ui.global::<AppIcon>();
    for (platform, expected) in [("ohos", ["", "", ""]), ("linux", keys)] {
        system.set_platform(platform.into());
        assert_eq!(described(), expected, "{platform}");
    }

    // The card of a narrow window does, but not that of a phone.
    let inner = WindowInner::from_pub(ui.window());
    key(ui.window(), Key::Escape);
    assert!(inner.active_popups().is_empty(), "Escape closes the menu");
    ui.set_compact(true);
    ui.set_page("message".into());
    render(&window, 1200, 600, "label-menu");
    shown(
        ui.window(),
        AccessibleStringProperty::Id,
        "message-label-button",
    )
    .accessible_action(&AccessibilityAction::Default);
    for (platform, expected) in [("ohos", ["", "", ""]), ("linux", keys)] {
        system.set_platform(platform.into());
        assert_eq!(described(), expected, "{platform}, in the card");
    }
    assert!(inner.active_popups().is_empty(), "the card is no popup");

    // Settings can give a label another key, and take its key away.
    let shortcuts = ui.global::<Shortcuts>();
    shortcuts.set_label_1(ModelRc::new(VecModel::from(vec![Shortcut {
        keys: slint::Keys::from_parts(["w"]).unwrap(),
        character: true,
    }])));
    shortcuts.set_label_2(ModelRc::default());
    assert_eq!(described(), ["Keyboard shortcut, W", "", ""]);

    // A key that is off isn't shown.
    shortcuts.set_single_keys(false);
    assert_eq!(described(), ["", "", ""]);
}

#[test]
fn reply_mark_and_star_keys_keep_the_cursor() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailViewKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(1200, 600));
    let mut entries = (1..=3).map(message).collect::<Vec<_>>();
    entries[0].email.unread = true;
    entries[1].email.starred = true;
    ui.set_emails(ModelRc::new(VecModel::from(
        entries
            .iter()
            .map(|entry| entry.email.clone())
            .collect::<Vec<_>>(),
    )));
    ui.set_entries(ModelRc::new(VecModel::from(entries)));
    let selected = Rc::new(Cell::new(-1));
    let opened = selected.clone();
    ui.on_selected(move |id| opened.set(id));
    let acted = Rc::new(RefCell::new(Vec::<(i32, String)>::new()));
    let log = acted.clone();
    ui.on_acted(move |id, action| log.borrow_mut().push((id, action.into())));
    let log = acted.clone();
    ui.on_acted_on_open(move |action| log.borrow_mut().push((0, action.into())));
    let log = acted.clone();
    ui.on_acted_on_checked(move |action| log.borrow_mut().push((-1, action.into())));
    let log = acted.clone();
    ui.on_composed_from(move |action| log.borrow_mut().push((-2, action.into())));
    let searched = Rc::new(RefCell::new(String::new()));
    let query = searched.clone();
    ui.on_searched(move |text| *query.borrow_mut() = text.into());
    let take = || std::mem::take(&mut *acted.borrow_mut());
    let act = |id: i32, action: &str| (id, action.to_owned());
    let control_shift = |text: &str| {
        let window = ui.window();
        window.dispatch_event(WindowEvent::KeyPressed {
            text: Key::Control.into(),
        });
        chord(window, Key::Shift, text);
        window.dispatch_event(WindowEvent::KeyReleased {
            text: Key::Control.into(),
        });
    };
    ui.show().unwrap();
    ui.invoke_focus_list();

    // M and S give the cursor row the state it lacks, and the cursor stays,
    // as the row stays in the list.
    key(ui.window(), "m");
    key(ui.window(), "s");
    assert_eq!(take(), [act(1, "mark_read"), act(1, "star")]);
    assert_eq!(selected.get(), -1, "the cursor stays on its row");
    // Shift+I marks it read and Shift+U unread, unless it is already, and
    // Insert stars it as S does.
    chord(ui.window(), Key::Shift, "I");
    chord(ui.window(), Key::Shift, "U");
    key(ui.window(), Key::Insert);
    assert_eq!(take(), [act(1, "mark_read"), act(1, "star")]);
    key(ui.window(), Key::DownArrow);
    assert_eq!(selected.get(), 2);
    key(ui.window(), "m");
    key(ui.window(), "s");
    chord(ui.window(), Key::Shift, "I");
    chord(ui.window(), Key::Shift, "U");
    assert_eq!(
        take(),
        [
            act(2, "mark_unread"),
            act(2, "unstar"),
            act(2, "mark_unread")
        ]
    );
    assert_eq!(selected.get(), 2);
    chord(ui.window(), Key::Shift, "M");
    assert!(take().is_empty(), "Shift+M is not a shortcut");

    // Checked rows change together, as Rust works out from all of them.
    ui.set_checked_count(2);
    key(ui.window(), "m");
    key(ui.window(), "s");
    chord(ui.window(), Key::Shift, "I");
    chord(ui.window(), Key::Shift, "U");
    key(ui.window(), Key::Insert);
    assert_eq!(
        take(),
        [
            act(-1, "toggle_read"),
            act(-1, "toggle_star"),
            act(-1, "mark_read"),
            act(-1, "mark_unread"),
            act(-1, "toggle_star"),
        ]
    );
    ui.set_checked_count(0);

    // Replies and forwards start from the open conversation. Forward has
    // Ctrl+Shift+F too.
    chord(ui.window(), Key::Control, "r");
    control_shift("R");
    chord(ui.window(), Key::Control, "l");
    control_shift("F");
    assert_eq!(
        take(),
        [
            act(-2, "reply"),
            act(-2, "reply_all"),
            act(-2, "forward"),
            act(-2, "forward")
        ]
    );

    // In the reader they act on the open conversation, as its toolbar does.
    // It is read, so Shift+I has nothing to do.
    key(ui.window(), Key::Return);
    key(ui.window(), "m");
    key(ui.window(), "s");
    chord(ui.window(), Key::Shift, "I");
    chord(ui.window(), Key::Shift, "U");
    key(ui.window(), Key::Insert);
    chord(ui.window(), Key::Control, "r");
    control_shift("R");
    chord(ui.window(), Key::Control, "l");
    control_shift("F");
    assert_eq!(
        take(),
        [
            act(0, "mark_unread"),
            act(0, "star"),
            act(0, "mark_unread"),
            act(0, "star"),
            act(-2, "reply"),
            act(-2, "reply_all"),
            act(-2, "forward"),
            act(-2, "forward"),
        ]
    );

    // A draft has nothing to reply to, and no read state or star to change.
    ui.set_draft(true);
    key(ui.window(), "m");
    key(ui.window(), "s");
    chord(ui.window(), Key::Shift, "U");
    key(ui.window(), Key::Insert);
    chord(ui.window(), Key::Control, "r");
    assert!(take().is_empty());
    ui.invoke_focus_list();
    chord(ui.window(), Key::Control, "r");
    assert!(take().is_empty(), "nor from the list");
    ui.set_draft(false);

    // With single-key shortcuts off, letters and the slash do nothing, in
    // the list and the reader, while keys with Ctrl and Insert still act.
    ui.global::<Shortcuts>().set_single_keys(false);
    for letter in ["m", "s", "a", "j", "/"] {
        key(ui.window(), letter);
    }
    chord(ui.window(), Key::Shift, "I");
    chord(ui.window(), Key::Shift, "U");
    key(ui.window(), Key::Insert);
    chord(ui.window(), Key::Control, "r");
    assert_eq!(take(), [act(2, "unstar"), act(-2, "reply")]);
    assert!(
        searched.borrow().is_empty(),
        "the slash leaves search alone"
    );
    key(ui.window(), Key::Return);
    for letter in ["m", "s", "a", "j"] {
        key(ui.window(), letter);
    }
    chord(ui.window(), Key::Shift, "U");
    key(ui.window(), Key::Insert);
    assert_eq!(take(), [act(0, "star")]);
    ui.global::<Shortcuts>().set_single_keys(true);
    ui.invoke_focus_list();

    // Typing in search is not a shortcut.
    key(ui.window(), "/");
    key(ui.window(), "m");
    key(ui.window(), "s");
    chord(ui.window(), Key::Control, "r");
    assert_eq!(searched.borrow().as_str(), "ms");
    assert!(take().is_empty());
}

/// What the list asks Rust to check (#710).
#[derive(Default)]
struct Checks {
    one: RefCell<Vec<(i32, bool)>>,
    all: RefCell<Vec<bool>>,
    ranges: RefCell<Vec<(i32, i32, i32)>>,
}

fn log_checks(ui: &MailKeyboardHarness) -> Rc<Checks> {
    let checks = Rc::new(Checks::default());
    let log = checks.clone();
    ui.on_checked(move |id, value| log.one.borrow_mut().push((id, value)));
    let log = checks.clone();
    ui.on_all_checked(move |value| log.all.borrow_mut().push(value));
    let log = checks.clone();
    ui.on_ranged(move |anchor, target, previous| {
        log.ranges.borrow_mut().push((anchor, target, previous))
    });
    checks
}

/// Six messages under one header, the first one open.
fn six_messages(ui: &MailKeyboardHarness) {
    let mut rows = (1..=6).map(message).collect::<Vec<_>>();
    rows[0].email.selected = true;
    ui.set_emails(ModelRc::new(VecModel::from(
        rows.iter().map(|row| row.email.clone()).collect::<Vec<_>>(),
    )));
    let mut entries = vec![header("today")];
    entries.extend(rows);
    ui.set_entries(ModelRc::new(VecModel::from(entries)));
}

/// The shown element whose accessible `property` is `value`, if any.
fn find(window: &slint::Window, property: AccessibleStringProperty, value: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item.is_visible() && item.accessible_string_property(property).as_deref() == Some(value)
        {
            std::ops::ControlFlow::Break(item.clone())
        } else {
            std::ops::ControlFlow::Continue(())
        }
    })
}

/// The shown element whose accessible `property` is `value`.
fn shown(window: &slint::Window, property: AccessibleStringProperty, value: &str) -> ItemRc {
    find(window, property, value).unwrap_or_else(|| panic!("{value} is shown"))
}

/// A point in `item`, `across` of the way along it, in the window.
fn point_in(item: &ItemRc, across: f32) -> slint::LogicalPosition {
    let geometry = item.geometry();
    let origin = item.map_to_native_window(geometry.origin);
    slint::LogicalPosition::new(
        origin.x + geometry.width() * across,
        origin.y + geometry.height() / 2.0,
    )
}

/// A message row's text, clear of its checkbox and of the actions hover shows.
/// The whole row must be in view, so a click on it can't land elsewhere.
fn row_text(window: &slint::Window, id: i32) -> slint::LogicalPosition {
    let height = window.size().to_logical(window.scale_factor()).height;
    point_in(&whole_row(window, id, 0.0, height), 0.45)
}

/// A message row, which must be in view between `top` and `bottom`.
fn whole_row(window: &slint::Window, id: i32, top: f32, bottom: f32) -> ItemRc {
    let row = shown(
        window,
        AccessibleStringProperty::Id,
        &format!("mail-row-{id}"),
    );
    let start = row.map_to_window(row.geometry().origin).y;
    let end = start + row.geometry().height();
    assert!(
        start >= top && end <= bottom,
        "mail-row-{id} is in view, {start} to {end} between {top} and {bottom}"
    );
    row
}

fn press(window: &slint::Window, position: slint::LogicalPosition, button: PointerEventButton) {
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn holding(window: &slint::Window, modifier: slint::platform::Key, action: impl FnOnce()) {
    window.dispatch_event(WindowEvent::KeyPressed {
        text: modifier.into(),
    });
    action();
    window.dispatch_event(WindowEvent::KeyReleased {
        text: modifier.into(),
    });
}

/// A row's menu finds the mail of whom it names first, by their address. A
/// row that names those the mail went to has no sender to look for.
#[test]
fn a_rows_menu_finds_the_mail_of_its_sender() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 600));
    let found = Rc::new(RefCell::new(Vec::new()));
    let list = found.clone();
    ui.global::<SenderSearch>()
        .on_find(move |address| list.borrow_mut().push(address.to_string()));
    ui.show().unwrap();
    // The entry of the open menu, by its title.
    let entry = |title: &str| {
        let popups = WindowInner::from_pub(ui.window());
        let popups = popups.active_popups();
        popups.iter().find_map(|popup| {
            ItemRc::new_root(popup.component.clone()).visit_descendants(|item| {
                let label = item.accessible_string_property(AccessibleStringProperty::Label);
                if item.is_visible() && label.as_deref() == Some(title) {
                    std::ops::ControlFlow::Break(item.clone())
                } else {
                    std::ops::ControlFlow::Continue(())
                }
            })
        })
    };
    let open = |to_others: bool, address: &str, role: MailboxRole| {
        WindowInner::from_pub(ui.window()).close_all_popups();
        let mut row = message(1);
        row.email.sender = "Ana, Ben".into();
        row.email.address = address.into();
        row.email.to_others = to_others;
        ui.set_role(role);
        ui.set_emails(ModelRc::new(VecModel::from(vec![row.email.clone()])));
        ui.set_entries(ModelRc::new(VecModel::from(vec![row])));
        render(&window, 500, 600, "sender-menu");
        let at = row_text(ui.window(), 1);
        press(ui.window(), at, PointerEventButton::Right);
        render(&window, 500, 600, "sender-menu");
        assert!(entry("Mark as unread").is_some(), "the menu is open");
        entry("Find mail from this sender")
    };
    let (ana, none) = ("ana@example.com", MailboxRole::None);

    let find = open(false, ana, none).expect("mail from others has it");
    press(ui.window(), point_in(&find, 0.5), PointerEventButton::Left);
    assert_eq!(found.take(), [ana]);
    assert!(open(true, ana, none).is_none(), "mail sent to others");
    assert!(open(false, "", none).is_none(), "no address");
    assert!(open(false, ana, MailboxRole::Drafts).is_none(), "a draft");
    assert!(open(false, ana, MailboxRole::Sent).is_some());
}

#[test]
fn shift_checks_ranges_and_ctrl_a_checks_every_message() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 1000));
    six_messages(&ui);
    let opened = Rc::new(Cell::new(-1));
    let target = opened.clone();
    ui.on_selected(move |id| target.set(id));
    let checks = log_checks(&ui);
    ui.show().unwrap();
    render(&window, 500, 1000, "ranges");
    ui.invoke_focus_list();
    assert_eq!(ui.get_cursor(), 1);

    // Shift+Down checks from the cursor on, and going back shrinks the range.
    chord(ui.window(), Key::Shift, Key::DownArrow);
    chord(ui.window(), Key::Shift, Key::DownArrow);
    chord(ui.window(), Key::Shift, Key::UpArrow);
    assert_eq!(*checks.ranges.borrow(), [(1, 2, -1), (1, 3, 2), (1, 2, 3)]);
    assert_eq!(ui.get_cursor(), 2);
    assert_eq!(opened.get(), -1, "a range leaves the open message");

    // Moving without Shift takes the anchor along.
    key(ui.window(), Key::DownArrow);
    assert_eq!(opened.get(), 3);
    checks.ranges.borrow_mut().clear();
    chord(ui.window(), Key::Shift, Key::End);
    chord(ui.window(), Key::Shift, Key::Home);
    assert_eq!(*checks.ranges.borrow(), [(3, 6, -1), (3, 1, 6)]);
    assert_eq!(ui.get_cursor(), 1);

    // Space checks the message under the cursor, and a range goes on from it.
    key(ui.window(), Key::Space);
    assert_eq!(*checks.one.borrow(), [(1, true)]);
    checks.ranges.borrow_mut().clear();
    chord(ui.window(), Key::Shift, Key::PageDown);
    assert_eq!(checks.ranges.borrow().first().map(|range| range.0), Some(1));

    // Ctrl+A, Command-A on a Mac, checks every loaded message. Control with
    // Shift or another letter doesn't.
    chord(ui.window(), Key::Control, "a");
    assert_eq!(*checks.all.borrow(), [true]);
    holding(ui.window(), Key::Shift, || {
        chord(ui.window(), Key::Control, "A")
    });
    chord(ui.window(), Key::Control, "e");
    assert_eq!(*checks.all.borrow(), [true]);
}

#[test]
fn ctrl_and_shift_clicks_check_messages_and_middle_click_opens_a_tab() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<TabsUi>().set_enabled(true);
    let tabs = Rc::new(RefCell::new(Vec::new()));
    let log = tabs.clone();
    ui.global::<TabsUi>()
        .on_open_conversation(move |id, shown| log.borrow_mut().push((id, shown)));
    ui.window().set_size(slint::PhysicalSize::new(500, 1000));
    six_messages(&ui);
    let opened = Rc::new(Cell::new(-1));
    let target = opened.clone();
    ui.on_selected(move |id| target.set(id));
    let checks = log_checks(&ui);
    ui.show().unwrap();
    render(&window, 500, 1000, "clicks");
    let software = window;
    let window = ui.window();

    // Ctrl+click, Command-click on a Mac, checks a second message and keeps
    // the open one with it. It opens neither the message nor a tab.
    holding(window, Key::Control, || {
        press(window, row_text(window, 3), PointerEventButton::Left)
    });
    assert_eq!(*checks.one.borrow(), [(1, true), (3, true)]);
    assert!(tabs.borrow().is_empty());
    assert_eq!(opened.get(), -1);
    ui.set_checked_count(2);

    // Shift+click checks from the last click, and a shorter range from the
    // same anchor takes back the rest.
    holding(window, Key::Shift, || {
        press(window, row_text(window, 5), PointerEventButton::Left)
    });
    holding(window, Key::Shift, || {
        press(window, row_text(window, 4), PointerEventButton::Left)
    });
    assert_eq!(*checks.ranges.borrow(), [(3, 5, -1), (3, 4, 5)]);

    // A click opens a message and anchors there. On a message outside the
    // selection it clears the selection, as a plain click does in other
    // lists (#1399).
    press(window, row_text(window, 2), PointerEventButton::Left);
    assert_eq!(opened.get(), 2);
    assert_eq!(*checks.all.borrow(), [false]);
    ui.set_checked_count(0);
    holding(window, Key::Shift, || {
        press(window, row_text(window, 6), PointerEventButton::Left)
    });
    assert_eq!(checks.ranges.borrow().last(), Some(&(2, 6, -1)));
    ui.set_checked_count(5);

    // With messages checked, Ctrl+click changes only the one clicked.
    checks.one.borrow_mut().clear();
    holding(window, Key::Control, || {
        press(window, row_text(window, 4), PointerEventButton::Left)
    });
    assert_eq!(*checks.one.borrow(), [(4, true)]);

    // Shift+click on a checkbox checks a range too.
    let checkbox = shown(window, AccessibleStringProperty::Label, "Select Sender 1");
    holding(window, Key::Shift, || {
        press(window, point_in(&checkbox, 0.5), PointerEventButton::Left)
    });
    assert_eq!(checks.ranges.borrow().last(), Some(&(4, 1, -1)));
    assert_eq!(
        checks.one.borrow().len(),
        1,
        "the checkbox checks a range only"
    );

    // Middle-click opens a message in a background tab, Shift opens it at once.
    press(window, row_text(window, 6), PointerEventButton::Middle);
    holding(window, Key::Shift, || {
        press(window, row_text(window, 5), PointerEventButton::Middle)
    });
    assert_eq!(*tabs.borrow(), [(6, false), (5, true)]);
    assert_eq!(opened.get(), 2);

    // A window narrow enough for the compact layout takes the same clicks
    // with Shift and Ctrl, while a plain tap still opens the message.
    ui.set_compact(true);
    ui.set_checked_count(0);
    render(&software, 500, 1000, "compact clicks");
    checks.one.borrow_mut().clear();
    checks.ranges.borrow_mut().clear();
    holding(window, Key::Control, || {
        press(window, row_text(window, 5), PointerEventButton::Left)
    });
    assert_eq!(*checks.one.borrow(), [(1, true), (5, true)]);
    holding(window, Key::Shift, || {
        press(window, row_text(window, 3), PointerEventButton::Left)
    });
    assert_eq!(*checks.ranges.borrow(), [(5, 3, -1)]);
    assert_eq!(opened.get(), 2);
    press(window, row_text(window, 4), PointerEventButton::Left);
    assert_eq!(opened.get(), 4);
}

/// A plain click leaves only its own message selected (#1399), without
/// getting in the way of a drag or a double-click. A finger's tap checks and
/// unchecks messages, as on a phone.
#[test]
fn a_plain_click_ends_the_selection() {
    let software = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(software.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.global::<ReaderWindows>().set_available(true);
    let windows = Rc::new(RefCell::new(Vec::new()));
    let log = windows.clone();
    ui.global::<ReaderWindows>()
        .on_open(move |id| log.borrow_mut().push(id));
    // A drag carries how many messages are checked. The app knows that by
    // itself, and the list can't see it change.
    let picked = Rc::new(Cell::new(0));
    let count = picked.clone();
    ui.global::<MailDragApi>().on_make_transfer(move |_, _| {
        let mut transfer = slint::DataTransfer::default();
        transfer.set_user_data(Rc::new(count.get()));
        transfer
    });
    let carried = Rc::new(Cell::new(0));
    let dropped = carried.clone();
    ui.on_dropped(move |data| {
        let count = data.user_data().unwrap().downcast::<usize>().unwrap();
        dropped.set(*count);
    });
    ui.window().set_size(slint::PhysicalSize::new(500, 1000));
    six_messages(&ui);
    let opened = Rc::new(Cell::new(-1));
    let target = opened.clone();
    ui.on_selected(move |id| target.set(id));
    // Checks messages as the app does, for the list to show.
    let check = |ids: &[i32]| {
        let ui = ui.as_weak().unwrap();
        let entries = ui.get_entries();
        for index in 0..entries.row_count() {
            let mut entry = entries.row_data(index).unwrap();
            entry.email.checked = !entry.is_header && ids.contains(&entry.email.id);
            entries.set_row_data(index, entry);
        }
        picked.set(ids.len());
        ui.set_checked_count(ids.len() as i32);
        render(&software, 500, 1000, "a plain click");
    };
    let weak = ui.as_weak();
    ui.on_all_checked(move |checked| {
        assert!(!checked);
        let ui = weak.unwrap();
        let entries = ui.get_entries();
        for index in 0..entries.row_count() {
            let mut entry = entries.row_data(index).unwrap();
            entry.email.checked = false;
            entries.set_row_data(index, entry);
        }
        ui.set_checked_count(0);
    });
    ui.show().unwrap();
    let window = ui.window();
    let left = PointerEventButton::Left;

    // On another message the press ends it. The rows stay where they are for
    // the second click of a double-click, and then take the toolbar's room.
    check(&[1, 2]);
    let position = row_text(window, 5);
    press(window, position, left);
    assert_eq!((opened.get(), ui.get_checked_count()), (5, 0));
    render(&software, 500, 1000, "a plain click");
    press(window, position, left);
    assert_eq!(opened.get(), 5);
    assert_eq!(*windows.borrow(), [5]);
    std::thread::sleep(std::time::Duration::from_millis(600));
    render(&software, 500, 1000, "a plain click");
    assert!(row_text(window, 5).y < position.y);

    // On a checked message the click ends it, as when all are checked.
    check(&[1, 2, 3, 4, 5, 6]);
    let position = row_text(window, 3);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: left,
    });
    assert_eq!((opened.get(), ui.get_checked_count()), (3, 6));
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: left,
    });
    assert_eq!(ui.get_checked_count(), 0);

    // A drag takes the checked messages along, also those checked after the one
    // it begins on, and they stay checked. It can begin on the message's box too.
    for (on_box, ids) in [(true, &[1, 2, 3, 4][..]), (false, &[1, 2, 3])] {
        check(&[2]);
        let position = if on_box {
            let label = AccessibleStringProperty::Label;
            point_in(&shown(window, label, "Deselect Sender 2"), 0.5)
        } else {
            row_text(window, 2)
        };
        window.dispatch_event(WindowEvent::PointerMoved { position });
        check(ids);
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed {
            position,
            button: left,
        });
        for across in [10.0, 20.0, 40.0] {
            window.dispatch_event(WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(position.x + across, position.y),
            });
        }
        window.dispatch_event(WindowEvent::PointerReleased {
            position,
            button: left,
        });
        assert_eq!(
            (carried.replace(0), ui.get_checked_count()),
            (ids.len(), ids.len() as i32),
            "on its box: {on_box}"
        );
    }

    // A finger checks another message, or unchecks one, and opens neither.
    let last = opened.get();
    let checks = log_checks(&ui);
    for (id, checked) in [(6, true), (1, false)] {
        let position = row_text(window, id);
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            window.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(position.x, position.y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
            std::thread::sleep(std::time::Duration::from_millis(150));
            slint::platform::update_timers_and_animations();
        }
        assert_eq!(checks.one.take(), [(id, checked)]);
        assert_eq!(*checks.all.borrow(), [false; 0]);
        assert_eq!(opened.get(), last);
    }
}

/// The toolbar counts the selection, messages the list hasn't loaded yet
/// included, and its box selects all of the list or clears it (#710).
#[test]
fn the_toolbar_counts_the_selection_and_its_box_takes_the_whole_list() {
    use AccessibleStringProperty::Label;
    let software = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(software.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 1000));
    six_messages(&ui);
    ui.set_more(true);
    let checks = log_checks(&ui);
    let whole = ui.global::<WholeListUi>();
    ui.show().unwrap();
    let window = ui.window();
    let press_box = |label: &str| {
        let select = shown(window, Label, label);
        press(window, point_in(&select, 0.5), PointerEventButton::Left);
    };

    // Some messages, or all the loaded ones of a list that goes on.
    for (count, text) in [(3, "3 selected"), (6, "6 selected")] {
        ui.set_checked_count(count);
        render(&software, 500, 1000, "some messages selected");
        shown(window, Label, text);
        press_box("Select all");
    }
    assert_eq!(*checks.all.borrow(), [true, true]);

    // All of the list.
    whole.set_all(true);
    whole.set_past_loaded(true);
    ui.set_checked_count(2345);
    render(&software, 500, 1000, "all of the list selected");
    shown(window, Label, "2345 selected");
    press_box("Clear selection");
    assert_eq!(*checks.all.borrow(), [true, true, false]);

    // The count goes with the selection.
    whole.set_all(false);
    whole.set_past_loaded(false);
    ui.set_checked_count(0);
    render(&software, 500, 1000, "nothing selected");
    assert!(find(window, Label, "0 selected").is_none());
}

/// The mail view with messages, one of them open, and what was done to them.
struct Mail {
    ui: MailViewKeyboardHarness,
    window: Rc<MinimalSoftwareWindow>,
    done: Rc<RefCell<Vec<String>>>,
}

impl Mail {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = MailViewKeyboardHarness::new().unwrap();
        form_focus::connect(&ui);
        ui.global::<MailListNavigation>()
            .on_target(mail_navigation::target);
        ui.global::<MotionSettings>().set_enabled(false);
        ui.global::<LocalMailUi>().set_can_send(true);
        ui.global::<QuickReply>().set_ready(true);
        ui.window().set_size(slint::PhysicalSize::new(1320, 900));
        let mut entries: Vec<_> = (1..=20).map(message).collect();
        entries[1].email.selected = true;
        ui.set_emails(ModelRc::new(VecModel::from(
            entries
                .iter()
                .map(|entry| entry.email.clone())
                .collect::<Vec<_>>(),
        )));
        ui.set_entries(ModelRc::new(VecModel::from(entries)));
        let done = Rc::new(RefCell::new(Vec::new()));
        let noting = |done: &Rc<RefCell<Vec<String>>>| {
            let done = done.clone();
            move |what: String| done.borrow_mut().push(what)
        };
        let noted_down = noting(&done);
        ui.on_acted(move |id, action| noted_down(format!("{action} {id}")));
        let noted_down = noting(&done);
        ui.on_acted_on_open(move |action| noted_down(format!("{action} the open one")));
        let noted_down = noting(&done);
        ui.on_acted_on_checked(move |action| noted_down(format!("{action} the checked ones")));
        let noted_down = noting(&done);
        ui.on_composed(move || noted_down("compose".into()));
        let noted_down = noting(&done);
        ui.on_composed_from(move |action| noted_down(action.into()));
        ui.show().unwrap();
        let mail = Self { ui, window, done };
        mail.settle();
        mail
    }

    /// Lets what follows from a change of layout happen. The window can be drawn
    /// before the timers run.
    fn changed(&self, draws_first: bool) {
        if draws_first {
            self.window.request_redraw();
            self.window.draw_if_needed(|renderer| {
                let mut pixels = vec![Rgb8Pixel::default(); 1320 * 900];
                renderer.render(&mut pixels, 1320);
            });
        }
        self.settle();
    }

    /// Long enough for keys that wait to come back to the page.
    fn settle(&self) {
        for _ in 0..4 {
            render(&self.window, 1320, 900, "layout");
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    }

    fn type_in(&self, text: &str) {
        for letter in text.chars() {
            key(self.ui.window(), letter);
        }
        self.settle();
    }

    fn done(&self) -> Vec<String> {
        self.done.take()
    }

    fn click(&self, label: &str) {
        let item = find(self.ui.window(), AccessibleStringProperty::Label, label)
            .unwrap_or_else(|| panic!("no {label}"));
        let size = item.geometry().size;
        let position = item.map_to_window(
            item.geometry().origin
                + i_slint_core::lengths::LogicalVector::new(size.width / 2., size.height / 2.),
        );
        let position = slint::LogicalPosition::new(position.x, position.y);
        let button = PointerEventButton::Left;
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }
}

type Changes = fn(&MailViewKeyboardHarness);
type Change = (&'static str, Changes);

const CHANGES: [Change; 6] = [
    ("narrower", |ui| ui.set_compact(true)),
    ("wider", |ui| ui.set_compact(false)),
    ("the one pane", |ui| ui.set_layout_mode("minimal".into())),
    ("both panes", |ui| ui.set_layout_mode("default".into())),
    ("the message's page", |ui| ui.set_page("message".into())),
    ("the list's page", |ui| ui.set_page("list".into())),
];

fn both_orders(changes: &[Change]) -> impl Iterator<Item = (&'static str, Changes, bool)> {
    [false, true].into_iter().flat_map(move |draws_first| {
        changes
            .iter()
            .map(move |(name, change)| (*name, *change, draws_first))
    })
}

/// The cursor stays in a message that is written over the mail, whatever
/// changes behind it, and the page has the keys again afterwards (#2152).
#[test]
fn another_layout_leaves_the_cursor_in_what_lies_over_the_mail() {
    let mail = Mail::new();
    let ui = &mail.ui;
    key(ui.window(), "a");
    assert_eq!(mail.done().len(), 1, "keys act on mail");
    ui.set_covered(true);
    mail.settle();
    ui.invoke_write();
    let mut written = String::new();
    for (name, change, draws_first) in both_orders(&CHANGES) {
        change(ui);
        mail.changed(draws_first);
        mail.type_in("maybe");
        written += "maybe";
        assert_eq!(ui.get_written(), written.as_str(), "{name}");
        assert_eq!(mail.done(), [""; 0], "{name}");
    }
    // What had the keys before may be gone, and closing gives them to nothing.
    ui.set_compact(true);
    mail.settle();
    ui.set_covered(false);
    mail.settle();
    key(ui.window(), "a");
    assert_eq!(mail.done().len(), 1, "the page has the keys again");
    assert_eq!(ui.get_written(), written.as_str());
}

/// With nothing over the mail, a field in it keeps the cursor as well.
#[test]
fn another_layout_leaves_the_cursor_in_the_search() {
    let mail = Mail::new();
    let ui = &mail.ui;
    // The narrow window would show the message.
    ui.set_page("message".into());
    mail.settle();
    key(ui.window(), "/");
    mail.settle();
    let mut written = String::new();
    for (compact, draws_first) in [(true, false), (false, false), (true, true), (false, true)] {
        ui.set_compact(compact);
        mail.changed(draws_first);
        mail.type_in("reader");
        written += "reader";
        assert_eq!(ui.get_query(), written.as_str(), "narrow: {compact}");
        assert_eq!(mail.done(), [""; 0], "narrow: {compact}");
    }
}

#[test]
fn another_layout_leaves_the_cursor_in_the_reply() {
    let mail = Mail::new();
    let ui = &mail.ui;
    let reply = ui.global::<QuickReply>();
    reply.set_offered(true);
    mail.settle();
    mail.click("Your reply");
    mail.type_in("a");
    let mut written = String::from("a");
    assert_eq!(reply.get_written(), "a");
    key(ui.window(), slint::platform::Key::Backspace);
    written.clear();
    for (name, change, draws_first) in both_orders(&CHANGES[..4]) {
        change(ui);
        mail.changed(draws_first);
        mail.type_in("maybe");
        written += "maybe";
        assert_eq!(reply.get_written(), written.as_str(), "{name}");
        assert_eq!(mail.done(), [""; 0], "{name}");
    }
}

/// A reply that was begun stays in a narrow window while its buttons are used,
/// until another message shows.
#[test]
fn a_begun_reply_stays_in_another_layout() {
    let mail = Mail::new();
    let ui = &mail.ui;
    ui.global::<QuickReply>().set_offered(true);
    mail.settle();
    mail.click("Your reply");
    ui.set_compact(true);
    mail.settle();
    let card = || find(ui.window(), AccessibleStringProperty::Label, "Your reply").is_some();
    assert!(card(), "while it has the cursor");
    input_method::leave_field(ui.window());
    mail.settle();
    assert!(!ui.global::<QuickReply>().get_focused());
    assert!(card(), "without the cursor");
    ui.global::<EmailReader>().set_message_id(3);
    mail.settle();
    assert!(!card(), "under another message");
}

/// How a button is pressed.
#[derive(Clone, Copy, Debug)]
enum By {
    Mouse,
    Keyboard,
}

impl Mail {
    fn named(&self, label: &str) -> Option<ItemRc> {
        find(self.ui.window(), AccessibleStringProperty::Label, label)
    }

    fn press_button(&self, label: &str, by: By) {
        match by {
            By::Mouse => self.click(label),
            By::Keyboard => {
                let item = self.named(label).unwrap_or_else(|| panic!("no {label}"));
                WindowInner::from_pub(self.ui.window()).set_focus_item(
                    &item,
                    true,
                    FocusReason::TabNavigation,
                );
                self.settle();
                key(self.ui.window(), slint::platform::Key::Return);
                self.settle();
            }
        }
    }

    fn start_in(&self, message: bool) {
        self.ui.invoke_focus_list();
        self.settle();
        if message {
            key(self.ui.window(), slint::platform::Key::F6);
            self.settle();
        }
        assert_eq!(self.ui.get_keys_place(), place(message));
    }

    /// Whether the next key goes to the message, or else to the list.
    fn key_goes_to(&self, message: bool, what: &str) {
        let selected = Rc::new(Cell::new(0));
        let count = selected.clone();
        self.ui.on_selected(move |_| count.set(count.get() + 1));
        key(self.ui.window(), slint::platform::Key::DownArrow);
        self.settle();
        assert_eq!(selected.get(), i32::from(!message), "{what}");
        assert_eq!(self.ui.get_keys_place(), place(message), "{what}");
        // A shortcut works as well.
        key(self.ui.window(), "a");
        assert_eq!(self.done().len(), 1, "{what}");
    }
}

fn place(message: bool) -> &'static str {
    if message { "message" } else { "list" }
}

impl Mail {
    /// The pointer over a row, whose buttons show then.
    fn point_at(&self, label: &str) {
        let item = self.named(label).unwrap_or_else(|| panic!("no {label}"));
        let place = item.map_to_window(item.geometry().center());
        let position = slint::LogicalPosition::new(place.x, place.y);
        self.ui
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.settle();
    }

    fn held(&self, key: impl Into<slint::SharedString>) {
        let text = key.into();
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text });
        self.settle();
    }
}

/// New email can open a window of its own, and the list or the message has the
/// keys once the person is back. So the button in the folders and the round one
/// leave them alone (#2154).
#[test]
fn a_click_on_new_email_leaves_the_keys() {
    let mail = Mail::new();
    for message in [false, true] {
        mail.start_in(message);
        mail.click("New email");
        assert_eq!(mail.done(), ["compose"]);
        mail.key_goes_to(message, &format!("New email, message: {message}"));
    }
    mail.ui.set_compact(true);
    mail.settle();
    mail.ui.invoke_focus_list();
    mail.settle();
    mail.click("New email");
    assert_eq!(mail.done(), ["compose"]);
    // The arrow keys open nothing in a list that has the window to itself.
    key(mail.ui.window(), slint::platform::Key::DownArrow);
    mail.settle();
    assert!(mail.ui.get_list_ring(), "the round one");
    key(mail.ui.window(), "a");
    assert_eq!(mail.done().len(), 1, "the round one");
}

/// A click on a date folds its messages, and the arrow keys go on in the list.
/// By keyboard the date keeps them.
#[test]
fn a_click_on_a_date_leaves_the_keys() {
    let mail = Mail::new();
    let mut rows = vec![header("today")];
    rows.extend((1..=6).map(message));
    rows[2].email.selected = true;
    mail.ui.set_entries(ModelRc::new(VecModel::from(rows)));
    mail.settle();
    let date = "Today, 0 messages";
    mail.start_in(false);
    mail.click(date);
    mail.key_goes_to(false, "a date");
    mail.start_in(false);
    mail.press_button(date, By::Keyboard);
    let selected = Rc::new(Cell::new(0));
    let count = selected.clone();
    mail.ui.on_selected(move |_| count.set(count.get() + 1));
    key(mail.ui.window(), slint::platform::Key::DownArrow);
    mail.settle();
    assert_eq!(selected.get(), 0, "the date keeps them");
}

/// The cursor can be on a row out of view, without its ring or scrolled away
/// with it. Once a button of another row was clicked, Delete doesn't take that
/// one, and the arrow keys go on from the row that was clicked.
#[test]
fn a_rows_button_leaves_no_row_to_delete_unseen() {
    let mail = Mail::new();
    let ui = &mail.ui;
    ui.set_layout_mode("minimal".into());
    ui.set_entries(ModelRc::new(VecModel::from_iter((1..=20).map(message))));
    ui.set_reader_empty(true);
    mail.settle();
    for (button, done, next) in [
        ("Star message", "star 4", "archive 4"),
        ("Mark as unread", "mark_unread 4", "archive 4"),
        ("Archive", "archive 4", "archive 5"),
        ("Move to trash", "trash 4", "archive 5"),
        ("Delete permanently…", "delete_permanently 4", "archive 5"),
    ] {
        let rows = (1..=20).map(|id| {
            let mut row = message(id);
            row.email.limits.deletes_for_good = button == "Delete permanently…";
            row
        });
        ui.set_entries(ModelRc::new(VecModel::from_iter(rows)));
        mail.settle();
        // The message was opened, and the list shows again.
        ui.invoke_focus_list();
        key(ui.window(), slint::platform::Key::Home);
        key(ui.window(), slint::platform::Key::Return);
        mail.settle();
        ui.set_page("list".into());
        mail.settle();
        assert!(!ui.get_list_ring(), "{button}");
        mail.done();
        let row = "Sender 4, Message 4, Keyboard test";
        mail.point_at(row);
        mail.click(button);
        assert_eq!(mail.done(), [done]);
        key(ui.window(), slint::platform::Key::Delete);
        key(ui.window(), "a");
        mail.settle();
        assert_eq!(mail.done(), [""; 0], "{button}");
        if next == "archive 5" {
            let rows = (1..=20).filter(|id| *id != 4).map(message);
            ui.set_entries(ModelRc::new(VecModel::from_iter(rows)));
            mail.settle();
        }
        key(ui.window(), slint::platform::Key::DownArrow);
        mail.settle();
        assert!(ui.get_list_ring(), "{button}");
        key(ui.window(), "a");
        assert_eq!(mail.done(), [next], "{button}");
    }

    ui.set_entries(ModelRc::new(VecModel::from_iter((1..=200).map(message))));
    mail.settle();
    ui.invoke_focus_list();
    key(ui.window(), slint::platform::Key::Home);
    key(ui.window(), slint::platform::Key::DownArrow);
    mail.settle();
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(600., 500.),
        delta_x: 0.,
        delta_y: -3000.,
    });
    mail.settle();
    assert!(ui.get_list_ring(), "the ring went with its row");
    let (id, row) = (3..=200)
        .map(|id| (id, format!("Sender {id}, Message {id}, Keyboard test")))
        .find(|(_, row)| {
            mail.named(row).is_some_and(|item| {
                let middle = item.map_to_window(item.geometry().center());
                (300.0..700.0).contains(&middle.y)
            })
        })
        .expect("rows further down show");
    mail.point_at(&row);
    mail.click("Star message");
    assert_eq!(mail.done(), [format!("star {id}")]);
    key(ui.window(), slint::platform::Key::Delete);
    key(ui.window(), "a");
    mail.settle();
    assert_eq!(mail.done(), [""; 0], "scrolled away");
    key(ui.window(), slint::platform::Key::DownArrow);
    mail.settle();
    key(ui.window(), "a");
    assert_eq!(mail.done(), [format!("archive {id}")], "scrolled away");
}

/// With "Go back to the list", the list has the keys as soon as the message is
/// gone. Return still held from the button opens nothing there, and the next
/// press does.
#[test]
fn a_held_key_opens_nothing_in_the_list_that_comes_back() {
    let mail = Mail::new();
    let ui = &mail.ui;
    ui.global::<AfterRemoval>().set_choice("list".into());
    for pressed in [slint::platform::Key::Return, slint::platform::Key::Space] {
        let rows = (1..=6).map(message).collect::<Vec<_>>();
        ui.set_entries(ModelRc::new(VecModel::from(rows)));
        ui.set_reader_empty(false);
        mail.settle();
        mail.start_in(false);
        let opened = Rc::new(Cell::new(0));
        let count = opened.clone();
        ui.on_selected(move |_| count.set(count.get() + 1));
        let archive = mail.named("Archive message").unwrap();
        WindowInner::from_pub(ui.window()).set_focus_item(
            &archive,
            true,
            FocusReason::TabNavigation,
        );
        mail.settle();
        let text: slint::SharedString = pressed.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        assert_eq!(mail.done().len(), 1, "{pressed:?}");
        // As the app does once the message has left.
        let rows = [1, 3, 4, 5, 6].map(message);
        ui.set_entries(ModelRc::new(VecModel::from_iter(rows)));
        ui.set_reader_empty(true);
        ui.set_list_row_below(3);
        ui.set_list_row_above(1);
        ui.set_list_shown(ui.get_list_shown() + 1);
        mail.settle();
        assert_eq!(ui.get_keys_place(), "list", "{pressed:?}");
        for _ in 0..3 {
            mail.held(pressed);
        }
        assert_eq!(opened.get(), 0, "{pressed:?}");
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        key(ui.window(), slint::platform::Key::Return);
        mail.settle();
        assert_eq!(opened.get(), 1, "{pressed:?}");
    }
}

/// A click above the message acts and leaves the keys where they were (#2154).
#[test]
fn a_click_above_the_message_leaves_the_keys() {
    let mail = Mail::new();
    for message in [false, true] {
        for label in ["Archive message", "Mark as unread", "Move to trash"] {
            mail.start_in(message);
            mail.click(label);
            assert_eq!(mail.done().len(), 1, "{label}");
            mail.key_goes_to(message, label);
        }
    }
}

/// Tab and Return press a button without leaving it, until it goes away with
/// the message. The list has the keys then.
#[test]
fn a_button_pressed_by_keyboard_keeps_the_keys_while_it_is_there() {
    let mail = Mail::new();
    let ui = &mail.ui;
    mail.start_in(false);
    mail.press_button("Archive message", By::Keyboard);
    key(ui.window(), slint::platform::Key::Return);
    assert_eq!(mail.done(), ["archive the open one"; 2]);
    ui.set_reader_empty(true);
    mail.settle();
    mail.key_goes_to(false, "without a message");
}

/// A click above the message takes the keys from a button that still has them
/// from before, and a field keeps them (#2154).
#[test]
fn a_click_above_the_message_frees_the_keys_of_a_button() {
    let mail = Mail::new();
    let window = WindowInner::from_pub(mail.ui.window());
    for message in [false, true] {
        mail.start_in(message);
        let other = mail.named("Move to trash").unwrap();
        window.set_focus_item(&other, true, FocusReason::TabNavigation);
        mail.settle();
        mail.click("Archive message");
        assert_eq!(mail.done().len(), 1);
        mail.key_goes_to(message, &format!("message: {message}"));
    }
    key(mail.ui.window(), "/");
    mail.settle();
    mail.click("Archive message");
    assert_eq!(mail.done().len(), 1);
    mail.type_in("a");
    assert_eq!(mail.ui.get_query(), "a");
}

/// What had the keys before a notice has them after it (#2159).
#[test]
fn a_closed_notice_leaves_the_keys() {
    let mail = Mail::new();
    let notice = mail.ui.global::<Notice>();
    let weak = mail.ui.as_weak();
    notice.on_dismiss(move || {
        weak.unwrap().global::<Notice>().set_shown(false);
    });
    for message in [false, true] {
        for by in [By::Mouse, By::Keyboard] {
            mail.start_in(message);
            notice.set_shown(true);
            mail.settle();
            mail.press_button("Close", by);
            assert!(!notice.get_shown());
            mail.key_goes_to(message, &format!("{by:?}, message: {message}"));
        }
    }
}

/// The message has the keys once its source or its text is closed (#1445).
#[test]
fn the_message_has_the_keys_after_its_source() {
    let mail = Mail::new();
    let ui = &mail.ui;
    for by in [By::Mouse, By::Keyboard] {
        mail.start_in(false);
        ui.set_source_mode(true);
        mail.settle();
        key(ui.window(), slint::platform::Key::F6);
        mail.press_button("Show email", by);
        assert!(!ui.get_source_mode());
        mail.key_goes_to(true, &format!("source, {by:?}"));

        mail.start_in(false);
        ui.set_text_mode(true);
        mail.settle();
        key(ui.window(), slint::platform::Key::F6);
        mail.press_button("Show rendered email", by);
        assert!(!ui.get_text_mode());
        mail.key_goes_to(true, &format!("text, {by:?}"));
    }
}

/// The find bar's own button closes it, and the message has the keys (#1304).
#[test]
fn the_message_has_the_keys_after_find() {
    let mail = Mail::new();
    let reader = mail.ui.global::<EmailReader>();
    reader.set_available(true);
    for by in [By::Mouse, By::Keyboard] {
        mail.start_in(false);
        mail.click("Find in message");
        assert!(reader.get_find_open());
        mail.press_button("Close find", by);
        assert!(!reader.get_find_open());
        mail.key_goes_to(true, &format!("{by:?}"));
    }
}

/// A key still held from pressing a button that went away does nothing, and
/// neither does a modifier alone. The next key acts.
#[test]
fn a_held_key_goes_nowhere_after_its_button() {
    let mail = Mail::new();
    let ui = &mail.ui;
    let opened = Rc::new(Cell::new(0));
    let count = opened.clone();
    ui.on_selected(move |_| count.set(count.get() + 1));
    mail.start_in(false);
    let notice = ui.global::<Notice>();
    let weak = ui.as_weak();
    notice.on_dismiss(move || {
        weak.unwrap().global::<Notice>().set_shown(false);
    });
    notice.set_shown(true);
    mail.settle();
    mail.press_button("Close", By::Keyboard);
    let text: slint::SharedString = slint::platform::Key::Return.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressRepeated { text });
    key(ui.window(), slint::platform::Key::Shift);
    mail.settle();
    assert_eq!(opened.get(), 0);
    let focus = WindowInner::from_pub(ui.window())
        .focus_item
        .borrow()
        .upgrade();
    assert!(focus.is_none(), "nothing moved");
    mail.key_goes_to(false, "the next key");
}

/// A click on a file of the message, on its download button or on the button
/// for the rest of them leaves the keys where they were (#1593, #2154).
#[test]
fn a_click_on_an_attachment_leaves_the_keys() {
    let mail = Mail::new();
    let files: Vec<_> = (1..=12)
        .map(|id| MailAttachment {
            id: id.to_string().into(),
            name: format!("File {id}.pdf").into(),
            format: "PDF".into(),
            previewable: true,
            ..Default::default()
        })
        .collect();
    let attachments = mail.ui.global::<MailAttachments>();
    let asked = Rc::new(RefCell::new(Vec::new()));
    attachments.on_command({
        let asked = asked.clone();
        move |what, id| asked.borrow_mut().push(format!("{what} {id}"))
    });
    attachments.set_above(true);
    attachments.set_rows(ModelRc::new(VecModel::from(files)));
    mail.settle();
    for message in [false, true] {
        mail.start_in(message);
        mail.click("File 1.pdf");
        assert_eq!(asked.take(), ["preview 1"]);
        mail.key_goes_to(message, &format!("a file, message: {message}"));

        mail.start_in(message);
        mail.click("Download");
        assert_eq!(asked.take(), ["download 1"]);
        mail.key_goes_to(message, &format!("its download, message: {message}"));

        mail.start_in(message);
        assert!(mail.named("File 12.pdf").is_none());
        let more = (2..12)
            .map(|count| format!("{count} more files"))
            .find(|label| mail.named(label).is_some())
            .expect("some files are left out");
        mail.click(&more);
        assert!(mail.named("File 12.pdf").is_some());
        mail.key_goes_to(message, &format!("the rest, message: {message}"));
        mail.click("Less");
    }
}

/// Space pressed after the button with the focus went away scrolls the message
/// for as long as it is held.
#[test]
fn space_held_after_a_button_went_scrolls_on() {
    let mail = Mail::new();
    let ui = &mail.ui;
    let reader = ui.global::<ReaderUi>();
    reader.set_email_content_aspect(12.0);
    mail.start_in(false);
    ui.set_source_mode(true);
    mail.settle();
    key(ui.window(), slint::platform::Key::F6);
    mail.press_button("Show email", By::Keyboard);
    assert!(!ui.get_source_mode());
    let mut place = reader.get_email_scroll_y();
    let text: slint::SharedString = " ".into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    mail.settle();
    for repeat in 0..4 {
        let now = reader.get_email_scroll_y();
        assert!(now < place, "{repeat}: {now} after {place}");
        place = now;
        mail.held(text.clone());
    }
}

/// Conversation 2 of three messages between two single ones, with its
/// messages below it where it is `opened`. They are -21 to -23.
fn a_conversation(ui: &MailKeyboardHarness, opened: bool, marked: i32) {
    let mut rows = (1..=3).map(message).collect::<Vec<_>>();
    rows[1].email.message_count = 3;
    rows[1].thread_expanded = opened;
    if opened {
        let messages = (1..=3).map(|index| {
            let mut row = message(-20 - index);
            row.email.subject = "Message 2".into();
            row.is_thread_child = true;
            row.parent_thread_id = 2;
            row.thread_message_index = index;
            row.thread_message_count = 3;
            row
        });
        rows.splice(2..2, messages);
    }
    for (index, row) in (0..).zip(&mut rows) {
        row.email_index = index;
        row.email.selected = row.email.id == marked;
    }
    let conversations = rows.iter().filter(|row| !row.is_thread_child);
    let conversations = conversations.map(|row| row.email.clone());
    ui.set_emails(ModelRc::new(VecModel::from_iter(conversations)));
    ui.global::<MailListNavigation>()
        .set_opened_messages(if opened { 3 } else { 0 });
    ui.set_entries(ModelRc::new(VecModel::from(rows)));
}

/// A point in the text of opened message `index` of conversation 2.
fn opened_message(window: &slint::Window, index: i32) -> slint::LogicalPosition {
    let id = format!("mail-row-2-message-{index}");
    point_in(&shown(window, AccessibleStringProperty::Id, &id), 0.45)
}

/// Right opens a conversation and goes into it, Left goes back to it and
/// then closes it. Enter takes the message that is marked.
#[test]
fn the_keys_open_and_close_a_conversation_in_the_list() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 900));
    a_conversation(&ui, false, 1);
    let log = Rc::new(RefCell::new(Vec::new()));
    let calls = log.clone();
    ui.on_selected(move |id| calls.borrow_mut().push(("marked", id)));
    let calls = log.clone();
    ui.on_opened(move |id| calls.borrow_mut().push(("opened", id)));
    let calls = log.clone();
    ui.on_toggled(move |id| calls.borrow_mut().push(("toggled", id)));
    ui.show().unwrap();
    ui.invoke_focus_list();
    let frame = || render(&window, 500, 900, "opened conversation");
    frame();
    let press_key = |pressed: Key| {
        key(ui.window(), pressed);
        frame();
        log.take()
    };

    assert_eq!(press_key(Key::DownArrow), [("marked", 2)]);
    assert_eq!(press_key(Key::LeftArrow), []);
    assert_eq!(press_key(Key::RightArrow), [("toggled", 2)]);
    a_conversation(&ui, true, 2);
    frame();
    assert_eq!(press_key(Key::RightArrow), [("marked", -21)]);
    assert_eq!(press_key(Key::DownArrow), [("marked", -22)]);
    assert_eq!(ui.get_cursor(), -22);
    assert_eq!(told(ui.window()), "Sender -22, Message 2, Message 2 of 3");
    assert_eq!(press_key(Key::Return), [("opened", -22)]);
    assert_eq!(press_key(Key::LeftArrow), [("marked", 2)]);
    assert_eq!(press_key(Key::LeftArrow), [("toggled", 2)]);
    a_conversation(&ui, false, 2);
    frame();
    assert_eq!(press_key(Key::DownArrow), [("marked", 3)]);
}

/// A selection is of conversations. Shift passes the opened messages by, and
/// Ctrl+click or Space on one checks its conversation.
#[test]
fn an_opened_message_checks_its_conversation() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 900));
    a_conversation(&ui, true, 2);
    let checks = log_checks(&ui);
    let marked = Rc::new(Cell::new(0));
    let target = marked.clone();
    ui.on_selected(move |id| target.set(id));
    ui.show().unwrap();
    ui.invoke_focus_list();
    render(&window, 500, 900, "selection");

    key(ui.window(), Key::DownArrow);
    assert_eq!(marked.get(), -21);
    holding(ui.window(), Key::Shift, || {
        key(ui.window(), Key::DownArrow);
    });
    assert_eq!(ui.get_cursor(), 3);
    assert_eq!(*checks.ranges.borrow(), [(2, 3, -1)]);

    a_conversation(&ui, true, -21);
    ui.set_checked_count(1);
    render(&window, 500, 900, "selection with one checked");
    checks.one.borrow_mut().clear();
    holding(ui.window(), Key::Control, || {
        press(
            ui.window(),
            opened_message(ui.window(), 3),
            PointerEventButton::Left,
        );
    });
    assert_eq!(*checks.one.borrow(), [(2, true)]);
    checks.one.borrow_mut().clear();
    key(ui.window(), Key::Space);
    assert_eq!(*checks.one.borrow(), [(2, true)]);

    // A tap does so as well while a phone's list selects.
    ui.set_compact(true);
    render(&window, 500, 900, "selection on a phone");
    checks.one.borrow_mut().clear();
    marked.set(0);
    press(
        ui.window(),
        opened_message(ui.window(), 2),
        PointerEventButton::Left,
    );
    assert_eq!(*checks.one.borrow(), [(2, true)]);
    assert_eq!(marked.get(), 0);
    ui.set_checked_count(0);
    press(
        ui.window(),
        opened_message(ui.window(), 2),
        PointerEventButton::Left,
    );
    assert_eq!(marked.get(), -22);
}

/// A click on the number, or on something else in a row that doesn't open it,
/// gives the list the keys. They stay with the marked message, and with
/// nothing open no row has them until an arrow goes on from the one clicked.
#[test]
fn a_click_beside_a_message_leaves_the_keys_with_the_marked_one() {
    use slint::platform::Key;
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 900));
    a_conversation(&ui, false, -1);
    let log = Rc::new(RefCell::new(Vec::new()));
    let calls = log.clone();
    ui.on_selected(move |id| calls.borrow_mut().push(("marked", id)));
    let calls = log.clone();
    ui.on_acted(move |id, _| calls.borrow_mut().push(("acted on", id)));
    let calls = log.clone();
    ui.on_toggled(move |id| calls.borrow_mut().push(("toggled", id)));
    ui.show().unwrap();
    let frame = || render(&window, 500, 900, "beside a message");
    frame();
    let click = |label: &str| {
        // For a moment after a click the code's button says that it is copied,
        // and so does a text for screen readers.
        let copied = label.replace("Copy ", "Copied ");
        let root = ItemRc::new_root(WindowInner::from_pub(ui.window()).component());
        let button = root.visit_descendants(|item| {
            let named = item.accessible_string_property(AccessibleStringProperty::Label);
            let named = named.is_some_and(|name| name.as_str() == label || name.as_str() == copied);
            if named && item.is_visible() && item.accessible_role() == AccessibleRole::Button {
                std::ops::ControlFlow::Break(item.clone())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        });
        let button = button.unwrap_or_else(|| panic!("{label} is shown"));
        press(
            ui.window(),
            point_in(&button, 0.5),
            PointerEventButton::Left,
        );
        frame();
        log.take()
    };
    let press_key = |pressed: Key| {
        key(ui.window(), pressed);
        frame();
        log.take()
    };

    for (file, code) in [(false, false), (true, false), (false, true)] {
        let show = |opened: bool, marked: i32| {
            a_conversation(&ui, opened, marked);
            let rows = ui.get_entries();
            let mut row = rows.row_data(1).unwrap();
            if file {
                row.email.attachment.stem = "minutes".into();
                row.email.attachment.extension = ".pdf".into();
                row.email.attachment_total = 1;
            }
            if code {
                row.email.verification_code = "123456".into();
                row.email.verification_code_spelled = "1 2 3 4 5 6".into();
            }
            rows.set_row_data(1, row);
            frame();
        };
        let beside = |opened: bool| match (file, code) {
            (true, _) => "Download minutes.pdf",
            (_, true) => "Copy verification code 1 2 3 4 5 6",
            _ if opened => "Collapse conversation",
            _ => "Expand conversation",
        };
        let case = format!("{file} {code}");
        let toggled = if file || code {
            vec![]
        } else {
            vec![("toggled", 2)]
        };

        show(false, -1);
        assert_eq!(click(beside(false)), toggled, "{case}");
        assert_eq!(ui.get_cursor(), -1, "{case}");
        assert_eq!(press_key(Key::Delete), [], "{case}");
        assert_eq!(press_key(Key::DownArrow), [("marked", 2)], "{case}");

        // Another message is marked, or one of those the number closes.
        for (opened, marked) in [(false, 3), (true, -22)] {
            show(opened, marked);
            assert_eq!(click(beside(opened)), toggled, "{case}, {marked}");
            assert_eq!(ui.get_cursor(), marked, "{case}");
            // Delete takes it before the list goes on to the next.
            assert_eq!(press_key(Key::Delete)[0], ("acted on", marked), "{case}");
        }
    }

    // While a phone's list selects, a tap on the number checks.
    a_conversation(&ui, false, 3);
    let checks = log_checks(&ui);
    ui.set_compact(true);
    ui.set_checked_count(1);
    frame();
    assert_eq!(click("Expand conversation"), []);
    assert_eq!(*checks.one.borrow(), [(2, true)]);
}

/// A click on a button of another row leaves the keys with the message that is
/// marked in an opened conversation, and Delete takes that one.
#[test]
fn a_button_of_another_row_leaves_the_keys_with_the_marked_message() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    let ui = MailKeyboardHarness::new().unwrap();
    ui.global::<MailListNavigation>()
        .on_target(mail_navigation::target);
    ui.global::<MotionSettings>().set_enabled(false);
    ui.window().set_size(slint::PhysicalSize::new(500, 900));
    a_conversation(&ui, true, 2);
    let acted = Rc::new(RefCell::new(Vec::new()));
    let calls = acted.clone();
    ui.on_acted(move |id, action| calls.borrow_mut().push((id, action.to_string())));
    let marked = Rc::new(Cell::new(0));
    let target = marked.clone();
    ui.on_selected(move |id| target.set(id));
    ui.show().unwrap();
    let frame = || render(&window, 500, 900, "a button of another row");
    frame();
    // By mouse, so that the cursor shows no ring.
    let second = opened_message(ui.window(), 2);
    press(ui.window(), second, PointerEventButton::Left);
    assert_eq!(marked.get(), -22);
    a_conversation(&ui, true, -22);
    frame();
    assert_eq!(ui.get_cursor(), -22);

    ui.window().dispatch_event(WindowEvent::PointerMoved {
        position: row_text(ui.window(), 3),
    });
    frame();
    let star = shown(ui.window(), AccessibleStringProperty::Label, "Star message");
    press(ui.window(), point_in(&star, 0.5), PointerEventButton::Left);
    frame();
    assert_eq!(acted.take(), [(3, "star".to_owned())]);
    assert_eq!(ui.get_cursor(), -22);
    key(ui.window(), slint::platform::Key::Delete);
    frame();
    let taken = acted.take();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].0, -22);
}
