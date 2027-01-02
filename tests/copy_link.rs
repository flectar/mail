//! "Copy link" in the menu of a row and in the More menu above a message puts
//! the message's link on the clipboard. Neither has the entry without one.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Clipboard, Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    import { Typeface } from "@look/font.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { MessageLink } from "../ui/message-link.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component CopyLinkHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;
        default-font-size: 12px;
        default-font-family: Typeface.family;
        in property <bool> phone;
        in property <string> address;

        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            emails: [{ id: 7, sender: "Sender", subject: "Hello", selected: true, link: root.address }];
            list_entries: [
                { email_index: 0, email: { id: 7, sender: "Sender", subject: "Hello", selected: true, link: root.address } },
            ];
            accent: AppTheme.accent;
            accent-soft: AppTheme.accent-soft;
            avatar-bg: AppTheme.avatar-bg;
            avatar-selected-bg: AppTheme.avatar-selected-bg;
            body-text: AppTheme.body;
            border: AppTheme.border;
            border-subtle: AppTheme.border-subtle;
            control-bg: AppTheme.control-bg;
            faint-text: AppTheme.faint;
            heading: AppTheme.heading;
            muted-control-bg: AppTheme.muted-control-bg;
            muted-text: AppTheme.muted;
            secondary-text: AppTheme.secondary;
            selected-row: AppTheme.selected-row;
            surface: AppTheme.surface;
            surface-raised: AppTheme.surface-raised;
            title-color: AppTheme.title;
            compact: root.phone;
            compact_page: "message";
        }
    }
}

const LINK: &str = "mid:plans@mail.example";
const ROWS: &str = "mid:row@mail.example";

thread_local! {
    /// What the app last copied.
    static COPIED: RefCell<String> = const { RefCell::new(String::new()) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        if clipboard == Clipboard::DefaultClipboard {
            COPIED.with(|copied| *copied.borrow_mut() = text.to_owned());
        }
    }
}

/// The roots of the window and of its open popups.
fn roots(window: &slint::Window) -> Vec<ItemRc> {
    let inner = WindowInner::from_pub(window);
    let mut roots = vec![ItemRc::new_root(inner.component())];
    roots.extend(
        inner
            .active_popups()
            .iter()
            .map(|popup| ItemRc::new_root(popup.component.clone())),
    );
    roots
}

/// The first shown element whose `property` is `value`, in the window and its
/// open popups.
fn find(window: &slint::Window, property: AccessibleStringProperty, value: &str) -> Option<ItemRc> {
    let mut found = None;
    for root in roots(window) {
        let _ = root.visit_descendants(|item| {
            if item.is_visible()
                && item.accessible_string_property(property).as_deref() == Some(value)
            {
                found = Some(item.clone());
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        if found.is_some() {
            break;
        }
    }
    found
}

/// Press and release `button` in the middle of `item`.
fn click(window: &slint::Window, item: &ItemRc, button: PointerEventButton) {
    let geometry = item.geometry();
    let middle = item.map_to_native_window(geometry.origin) + geometry.size.to_vector() / 2.0;
    let position = slint::LogicalPosition::new(middle.x, middle.y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    slint::platform::update_timers_and_animations();
}

/// Opens the menu that `button` opens on `item`, and finds "Copy link" there.
fn in_menu(window: &slint::Window, item: &ItemRc, button: PointerEventButton) -> Option<ItemRc> {
    click(window, item, button);
    let label = AccessibleStringProperty::Label;
    let open = ["Show message source", "Move to trash"];
    assert!(
        open.iter()
            .any(|entry| find(window, label, entry).is_some()),
        "the menu is open"
    );
    find(window, label, "Copy link")
}

fn close_menu(window: &slint::Window) {
    let text: slint::SharedString = Key::Escape.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

#[test]
fn both_menus_copy_the_link_to_a_message() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = CopyLinkHarness::new().unwrap();
    ui.show().unwrap();
    let window = ui.window();
    window.set_size(slint::PhysicalSize::new(1200, 800));
    slint::platform::update_timers_and_animations();
    let link = ui.global::<MessageLink>();
    let told = Rc::new(Cell::new(0));
    let tell = Rc::clone(&told);
    link.on_copied(move || tell.set(tell.get() + 1));
    let id = AccessibleStringProperty::Id;
    let more = || find(window, id, "message-more-actions-button").expect("the More button");
    let left = PointerEventButton::Left;

    assert!(in_menu(window, &more(), left).is_none());
    close_menu(window);
    link.set_shown(LINK.into());
    let entry = in_menu(window, &more(), left).expect("the More menu has it");
    click(window, &entry, left);
    assert_eq!((COPIED.take().as_str(), told.get()), (LINK, 1));
    // Nor is it there for a draft.
    ui.global::<ReaderUi>().set_selected_is_draft(true);
    assert!(in_menu(window, &more(), left).is_none());
    close_menu(window);

    let label = AccessibleStringProperty::Label;
    let row = || {
        let row = roots(window)[0].visit_descendants(|item| {
            match item.accessible_string_property(label) {
                Some(row) if row.contains("Sender") && row.contains("Hello") => {
                    ControlFlow::Break(item.clone())
                }
                _ => ControlFlow::Continue(()),
            }
        });
        row.expect("the row")
    };
    let right = PointerEventButton::Right;
    assert!(in_menu(window, &row(), right).is_none());
    close_menu(window);
    ui.set_address(ROWS.into());
    slint::platform::update_timers_and_animations();
    let entry = in_menu(window, &row(), right).expect("the row's menu has it");
    click(window, &entry, left);
    assert_eq!((COPIED.take().as_str(), told.get()), (ROWS, 2));
}
