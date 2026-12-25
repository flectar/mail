//! The More menu above a message names the mailing list's address in Reply to
//! list, and leaves the entry out without one and for a draft.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::Cell, ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component ReplyToListHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;
        in property <length> text-size: 12px;
        default-font-size: root.text-size;
        out property <string> composed;

        MailView {
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            emails: [{ id: 7, sender: "Sender", subject: "Hello", selected: true }];
            list_entries: [
                { email_index: 0, email: { id: 7, sender: "Sender", subject: "Hello", selected: true } },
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
            compose_message_action(action) => { root.composed = action; }
        }
    }
}

const TO_LIST: &str = "Reply to users@lists.example";

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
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

/// Click the middle of `item`, as the pointer does.
fn click(window: &slint::Window, item: &ItemRc) {
    let geometry = item.geometry();
    let middle = item.map_to_window(geometry.origin) + geometry.size.to_vector() / 2.0;
    let position = slint::LogicalPosition::new(middle.x, middle.y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    window.dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
    slint::platform::update_timers_and_animations();
}

/// Opens the More menu and finds `entry` in it, closing it again without one.
fn in_menu(window: &slint::Window, entry: &str) -> Option<ItemRc> {
    let label = AccessibleStringProperty::Label;
    let more = find(
        window,
        AccessibleStringProperty::Id,
        "message-more-actions-button",
    )
    .expect("the reader has a More button");
    click(window, &more);
    assert!(
        find(window, label, "Show message source").is_some(),
        "the menu is open"
    );
    let found = find(window, label, entry);
    if found.is_none() {
        let text: slint::SharedString = Key::Escape.into();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }
    found
}

#[test]
fn the_more_menu_names_the_lists_address() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = ReplyToListHarness::new().unwrap();
    ui.show().unwrap();
    let window = ui.window();
    window.set_size(slint::PhysicalSize::new(1200, 800));
    slint::platform::update_timers_and_animations();

    assert!(in_menu(window, TO_LIST).is_none());
    let email = ui.global::<EmailReader>();
    let room = Rc::new(Cell::new(0));
    let given = Rc::clone(&room);
    email.on_email_within(move |address, room| {
        given.set(room);
        let room = usize::try_from(room).unwrap();
        flectar_mail_core::link_safety::shown_email_within(&address, room).into()
    });
    email.set_reply_list("users@lists.example".into());
    ui.global::<ReaderUi>().set_selected_is_draft(true);
    assert!(in_menu(window, TO_LIST).is_none());
    ui.global::<ReaderUi>().set_selected_is_draft(false);

    // A long address keeps its domain, and has less room in larger text.
    let list = format!("{}@lists.example", "discussion-".repeat(9));
    email.set_reply_list(list.into());
    for (size, takes, title) in [
        (12.0, 95, "Reply to discussion-discus…@lists.example"),
        (18.0, 43, "Reply to …@lists.example"),
    ] {
        ui.set_text_size(size);
        assert!(in_menu(window, TO_LIST).is_none());
        assert_eq!(room.get(), takes);
        assert_eq!(email.invoke_reply_list_title(takes), title);
    }
    ui.set_text_size(12.0);
    email.set_reply_list("users@lists.example".into());

    let entry = in_menu(window, TO_LIST).expect("the menu names the list");
    entry.accessible_action(&AccessibilityAction::Default);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_composed(), "reply_list");
}
