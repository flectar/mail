//! Drive real keyboard events through the mail components without a display.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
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
    import { EmailRow, MailListEntry } from "../ui/models.slint";
    export { MailDragApi, MailListNavigation, MailNavigationTarget, EmailReader, ReaderItem } from "../ui/models.slint";
    export { AppTheme, MotionSettings } from "../ui/design-system.slint";
    export { Shortcut, Shortcuts } from "../ui/shortcuts.slint";
    export { TabsUi } from "../ui/components/tabs-ui.slint";
    export { WholeListUi } from "../ui/whole-list.slint";
    import { AppTheme } from "../ui/design-system.slint";
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    import { ReaderUi, ReaderWindows } from "../ui/reader-ui.slint";
    export { ReaderWindows }

    export component MailKeyboardHarness inherits Window {
        preferred-width: 500px;
        preferred-height: 400px;
        in-out property <[EmailRow]> emails;
        in-out property <[MailListEntry]> entries;
        in-out property <bool> preview: true;
        in-out property <bool> dark: false;
        in-out property <bool> more: false;
        in-out property <string> scope: "Inbox";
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
            can_load_more: root.more;
            selection-count: root.checked-count;
            compact: root.compact;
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
        in-out property <bool> trash: false;
        in-out property <bool> draft: false;
        in-out property <string> query;
        out property <string> page: view.compact-page;
        out property <bool> list-ring: view.list-focus-visible;
        callback selected(int);
        callback closed();
        callback acted(int, string);
        callback acted-on-open(string);
        callback acted-on-checked(string);
        callback composed();
        callback composed-from(string);
        callback searched(string);
        callback checked-mail();
        callback checked-all-mail();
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
            search_query <=> root.query;
            selection-count: root.checked-count;
            trash_view: root.trash;
            has_selected: true;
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
            bulk_message_action(action) => { root.acted-on-checked(action); }
            open_compose => { root.composed(); }
            compose_message_action(action) => { root.composed-from(action); }
            search_changed(query) => { root.searched(query); }
            check_mail_in_view => { root.checked-mail(); }
            sync_mail => { root.checked-all-mail(); }
        }
    }
}

// Compile the production resolver against this harness's generated UI types.
#[path = "../src/mail_navigation.rs"]
mod mail_navigation;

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
    assert_eq!(next.preceding_headers, 2);
    assert_eq!(next.preceding_messages, 1);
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
    let position = slint::LogicalPosition::new(220.0, 245.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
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
    assert!(
        !workspace.get_list_ring(),
        "layout changes restore list focus without an outline"
    );
    render(&window, 1200, 600, "workspace-minimal");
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
        1,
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

    ui.set_trash(true);
    selected.set(-1);
    key(ui.window(), Key::Delete);
    assert_eq!(take(), [(2, "delete_permanently".to_owned())]);
    assert_eq!(selected.get(), -1, "the cursor waits for the confirmation");
    ui.set_trash(false);

    ui.set_checked_count(2);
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
    let origin = item.map_to_window(geometry.origin);
    slint::LogicalPosition::new(
        origin.x + geometry.width() * across,
        origin.y + geometry.height() / 2.0,
    )
}

/// A message row's text, clear of its checkbox and of the actions hover shows.
/// The whole row must be in view, so a click on it can't land elsewhere.
fn row_text(window: &slint::Window, id: i32) -> slint::LogicalPosition {
    let row = shown(
        window,
        AccessibleStringProperty::Id,
        &format!("mail-row-{id}"),
    );
    let top = row.map_to_window(row.geometry().origin).y;
    let bottom = top + row.geometry().height();
    let height = window.size().to_logical(window.scale_factor()).height;
    assert!(
        top >= 0.0 && bottom <= height,
        "mail-row-{id} is in view, {top} to {bottom} of {height}"
    );
    point_in(&row, 0.45)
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
/// getting in the way of a drag, a double-click or a finger.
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
    ui.global::<MailDragApi>().on_make_transfer(|_, _| {
        let mut transfer = slint::DataTransfer::default();
        transfer.set_user_data(Rc::new(()));
        transfer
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

    // A drag takes the checked messages along, and they stay checked.
    check(&[1, 2, 3]);
    let position = row_text(window, 2);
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
    assert_eq!(ui.get_checked_count(), 3);

    // A finger opens a message, checked or not, and leaves the others checked.
    for id in [6, 1] {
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
        assert_eq!((opened.get(), ui.get_checked_count()), (id, 3));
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
