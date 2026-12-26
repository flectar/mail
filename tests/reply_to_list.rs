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
use std::{ops::ControlFlow, rc::Rc};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    import { Typeface } from "@look/font.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component ReplyToListHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;
        in property <length> text-size: 12px;
        default-font-size: root.text-size;
        default-font-family: Typeface.family;
        in property <bool> phone;
        in-out property <string> composed;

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
            compact: root.phone;
            compact_page: "message";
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

/// Opens the More menu and finds `entry` in it.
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
    find(window, label, entry)
}

fn close_menu(window: &slint::Window) {
    let text: slint::SharedString = Key::Escape.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    slint::platform::update_timers_and_animations();
}

#[test]
fn the_more_menu_names_the_lists_address() {
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = ReplyToListHarness::new().unwrap();
    ui.show().unwrap();
    let window = ui.window();
    window.set_size(slint::PhysicalSize::new(1200, 800));
    slint::platform::update_timers_and_animations();
    let email = ui.global::<EmailReader>();
    email.on_email_within(|address, room| {
        let room = usize::try_from(room).unwrap();
        flectar_mail_core::link_safety::shown_email_within(&address, room).into()
    });

    for _ in 0..2 {
        assert!(in_menu(window, TO_LIST).is_none());
        assert!(find(window, AccessibleStringProperty::Label, "Reply to list").is_none());
        close_menu(window);
        // Nor is it there for a draft.
        email.set_reply_list("users@lists.example".into());
        ui.global::<ReaderUi>().set_selected_is_draft(true);
    }
    ui.global::<ReaderUi>().set_selected_is_draft(false);

    let long = format!("{}@lists.example", "discussion-".repeat(9));
    let long = long.as_str();
    let wide_domain = "users@lists.example-org-mailing-lists-community.net";
    for (phone, size, address, title) in [
        (false, 12.0, "users@lists.example", TO_LIST),
        (
            false,
            12.0,
            long,
            "Reply to discussion-discussion-discuss…@lists.example",
        ),
        (false, 18.0, long, "Reply to discussio…@lists.example"),
        (true, 12.0, "users@lists.example", TO_LIST),
        (true, 18.0, long, "Reply to …@lists.example"),
        // The menu would cut the end of these domains.
        (true, 12.0, wide_domain, "Reply to list"),
        (true, 20.0, "users@googlegroups.com", "Reply to list"),
    ] {
        ui.set_phone(phone);
        let width = if phone { 390 } else { 1200 };
        window.set_size(slint::PhysicalSize::new(width, 800));
        ui.set_text_size(size);
        email.set_reply_list(address.into());
        slint::platform::update_timers_and_animations();
        let entry = in_menu(window, title);
        let entry = entry.unwrap_or_else(|| panic!("{address} at {size} isn't {title}"));
        entry.accessible_action(&AccessibilityAction::Default);
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_composed(), "reply_list");
        ui.set_composed("".into());
    }
}
