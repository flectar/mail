//! The button that opens what a reply quotes at its end. The message's body
//! draws it, and the interface over it gives it a name, a state, the keyboard
//! and room for a finger.
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, SharedString};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader, ReaderQuote } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component ReaderQuoteButtonHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;

        in property <bool> phone;

        MailView {
            compact: root.phone;
            compact-page: "message";
            width: parent.width;
            height: parent.height;
            available-width: parent.width;
            mail_sidebar_collapsed: true;
            show-avatars: false;
            has_selected: true;
            emails: [{ id: 1, sender: "Sender", subject: "Hello", selected: true }];
            list_entries: [
                { email_index: 0, email: { id: 1, sender: "Sender", subject: "Hello", selected: true } },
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
        }
    }
}

const NAME: &str = "Quoted text";

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

fn button(window: &slint::Window) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        let named = item
            .accessible_string_property(AccessibleStringProperty::Label)
            .is_some_and(|name| name.starts_with(NAME));
        if named && item.is_visible() {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// The name of what has the keyboard focus.
fn focused(window: &slint::Window) -> Option<SharedString> {
    let item = WindowInner::from_pub(window)
        .focus_item
        .borrow()
        .upgrade()?;
    item.accessible_string_property(AccessibleStringProperty::Label)
}

fn press(window: &slint::Window, key: impl Into<SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn the_button_has_a_name_a_state_the_keyboard_and_room_for_a_finger() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = ReaderQuoteButtonHarness::new().unwrap();
    ui.show().unwrap();
    let settle = || {
        for _ in 0..5 {
            clock.set(clock.get() + Duration::from_millis(100));
            slint::platform::update_timers_and_animations();
            window.draw_if_needed(|_| {});
        }
    };
    let toggled = Rc::new(RefCell::new(Vec::new()));
    let reader = ui.global::<EmailReader>();
    let seen = toggled.clone();
    reader.on_toggle_section(move |section| seen.borrow_mut().push(section));
    reader.set_available(true);

    for (phone, size, least) in [
        (false, slint::PhysicalSize::new(1200, 800), 24.0),
        (true, slint::PhysicalSize::new(390, 844), 44.0),
    ] {
        window.set_size(size);
        ui.set_phone(phone);
        reader.set_quote(ReaderQuote::default());
        settle();
        assert!(
            button(&window).is_none(),
            "phone {phone}: nothing is quoted"
        );

        let quote = ReaderQuote {
            shown: true,
            open: false,
            kind: 0,
            section: 3,
            x: 32.0,
            y: 60.0,
            width: 36.0,
            height: 18.0,
        };
        reader.set_quote(quote.clone());
        settle();
        let item = button(&window).unwrap_or_else(|| panic!("phone {phone}: a button"));
        assert_eq!(item.accessible_role(), AccessibleRole::Button);
        let state = |property| {
            button(&window)
                .unwrap()
                .accessible_string_property(property)
                .map(|value| value.to_string())
        };
        assert_eq!(
            state(AccessibleStringProperty::Expandable).as_deref(),
            Some("true")
        );
        assert_eq!(
            state(AccessibleStringProperty::Expanded).as_deref(),
            Some("false")
        );
        assert_eq!(
            state(AccessibleStringProperty::Description).as_deref(),
            Some("Show the quoted message")
        );
        let geometry = item.geometry();
        assert!(
            geometry.width() >= least && geometry.height() >= least,
            "phone {phone}: {geometry:?}"
        );

        // A press anywhere in its room, outside the drawn button too.
        let origin = item.map_to_window(geometry.origin);
        let position = LogicalPosition::new(origin.x + 3.0, origin.y + 3.0);
        for event in [
            WindowEvent::PointerPressed {
                position,
                button: PointerEventButton::Left,
            },
            WindowEvent::PointerReleased {
                position,
                button: PointerEventButton::Left,
            },
        ] {
            window.dispatch_event(event);
        }
        assert_eq!(toggled.take(), [3], "phone {phone}: a press");

        item.accessible_action(&AccessibilityAction::Default);
        assert_eq!(toggled.take(), [3], "phone {phone}: a screen reader");

        // Tab alone comes to it, and Space and Enter activate it then.
        let reached = (0..80).any(|_| {
            press(&window, Key::Tab);
            settle();
            focused(&window).as_deref() == Some(NAME)
        });
        assert!(reached, "phone {phone}: Tab never came to the button");
        assert!(toggled.take().is_empty(), "phone {phone}: Tab only moves");
        press(&window, " ");
        assert_eq!(toggled.take(), [3], "phone {phone}: Space");
        press(&window, Key::Return);
        assert_eq!(toggled.take(), [3], "phone {phone}: Enter");

        reader.set_quote(ReaderQuote {
            open: true,
            ..quote
        });
        settle();
        assert_eq!(
            state(AccessibleStringProperty::Expanded).as_deref(),
            Some("true")
        );
        assert_eq!(
            state(AccessibleStringProperty::Description).as_deref(),
            Some("Hide the quoted message")
        );
        // The command to close comes as the same action.
        item.accessible_action(&AccessibilityAction::Expand);
        assert_eq!(toggled.take(), [3], "phone {phone}: closed again");

        // One that doesn't just repeat a message is called what it is.
        for (kind, name) in [
            (1, "Quoted text with changes"),
            (2, "Quoted text that isn't in this conversation"),
        ] {
            reader.set_quote(ReaderQuote {
                kind,
                ..reader.get_quote()
            });
            settle();
            assert_eq!(
                state(AccessibleStringProperty::Label).as_deref(),
                Some(name)
            );
        }
    }
}
