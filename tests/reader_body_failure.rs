//! A message whose body couldn't be downloaded says so in the reader, with a
//! button that asks again, in place of loading forever (#1116).
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::item_tree::{ItemRc, ParentItemTraversalMode};
use i_slint_core::items::Clip;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, SharedString};
use std::{cell::Cell, cell::RefCell, ops::ControlFlow, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { AppTheme } from "../ui/design-system.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    import { MailView } from "../ui/views/mail-view.slint";
    export { EmailReader } from "../ui/models.slint";
    export { ReaderUi } from "../ui/reader-ui.slint";

    export component ReaderBodyFailureHarness inherits Window {
        preferred-width: 1200px;
        preferred-height: 800px;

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
        }
    }
}

const UNREACHABLE: &str =
    "This message couldn't be downloaded. Check the connection and try again.";
const FAILED: &str = "This message couldn't be downloaded.";
const TRY_AGAIN: &str = "Try again";
const ZOOM_IN: &str = "Zoom in";
const FIT: &str = "Fit to width";
const FIND: &str = "Find in message";
/// The message's text, which the reading pane's focus scope for the
/// message is labeled with.
const MESSAGE: &str = "Hello from the preview";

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

/// An element whose accessible label is `label`. The reader's notices are
/// built only while they show, so one that exists is one that shows.
fn find(window: &slint::Window, label: &str) -> Option<ItemRc> {
    let inner = WindowInner::from_pub(window);
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            ControlFlow::Break(item.clone())
        } else {
            ControlFlow::Continue(())
        }
    })
}

/// Every element whose accessible label is `label`.
fn find_all(window: &slint::Window, label: &str) -> Vec<ItemRc> {
    let inner = WindowInner::from_pub(window);
    let mut found = Vec::new();
    ItemRc::new_root(inner.component()).visit_descendants(|item| {
        if item
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            found.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

/// Whether Zoom in, Fit to width and Find in message show: no `visible`
/// of theirs or of an element around them hides them. Slint makes each
/// `visible` binding a clip, which clips while it is false. Scrolling the
/// message moves them out of view without hiding them, so it doesn't count.
fn body_controls(window: &slint::Window) -> [bool; 3] {
    [ZOOM_IN, FIT, FIND].map(|label| {
        let item = find(window, label).unwrap_or_else(|| panic!("{label} is in the toolbar"));
        shown(&item)
    })
}

fn shown(item: &ItemRc) -> bool {
    let mut current = Some(item.clone());
    while let Some(element) = current {
        if let Some(clip) = element.downcast::<Clip>() {
            let clip = clip.as_pin_ref();
            if clip.is_visibility_clip() && clip.clip() {
                return false;
            }
        }
        current = element.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    true
}

/// Where Zoom in, Fit to width and Find in message are in the window, and
/// whether they're in view, for a failed assertion's message.
fn body_controls_on_screen(window: &slint::Window) -> String {
    [ZOOM_IN, FIT, FIND]
        .map(|label| match find(window, label) {
            Some(item) => {
                let at = item.map_to_window(item.geometry().origin);
                format!("{label} at {:?}, in view {}", at, item.is_visible())
            }
            None => format!("{label} missing"),
        })
        .join("; ")
}

/// Whether keyboard focus is in the element labeled `label`.
fn focused_in(window: &slint::Window, label: &str) -> bool {
    let inner = WindowInner::from_pub(window);
    let mut item = inner.focus_item.borrow().upgrade();
    while let Some(current) = item {
        if current
            .accessible_string_property(AccessibleStringProperty::Label)
            .as_deref()
            == Some(label)
        {
            return true;
        }
        item = current.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    false
}

/// Whether keyboard focus is on an element that shows, if anywhere.
fn focus_shows(window: &slint::Window) -> bool {
    let inner = WindowInner::from_pub(window);
    let focused = inner.focus_item.borrow().upgrade();
    focused.is_none_or(|item| item.is_visible())
}

/// Whether anything has keyboard focus.
fn inner_focus_exists(window: &slint::Window) -> bool {
    WindowInner::from_pub(window)
        .focus_item
        .borrow()
        .upgrade()
        .is_some()
}

fn press(window: &slint::Window, key: slint::platform::Key) {
    let text = SharedString::from(key);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

#[test]
fn a_body_that_failed_to_download_says_so_and_asks_again() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless {
        window: window.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = ReaderBodyFailureHarness::new().unwrap();
    ui.global::<MotionSettings>().set_enabled(false);
    // Tab skips what has no visible area, so the window needs a size.
    ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    let reader = ui.global::<ReaderUi>();
    reader.set_selected_sender("Sender".into());
    reader.set_selected_subject("Hello".into());
    reader.set_selected_plain_text(MESSAGE.into());
    let email = ui.global::<EmailReader>();
    email.set_available(true);
    email.set_message_id(7);
    email.set_body_pending(true);
    let asked = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&asked);
    // As the app does, asking again clears the failure at once, and the
    // message shows loading until the body comes.
    let weak = ui.as_weak();
    email.on_retry_body(move |id| {
        record.borrow_mut().push(id);
        if let Some(ui) = weak.upgrade() {
            ui.global::<EmailReader>().set_body_failure("".into());
        }
    });
    ui.show().unwrap();
    let settle = || {
        clock.set(clock.get() + Duration::from_secs(1));
        slint::platform::update_timers_and_animations();
    };
    settle();

    // While it loads, it offers no retry.
    assert!(find(ui.window(), TRY_AGAIN).is_none());
    assert_eq!(body_controls(ui.window()), [true, true, true]);

    // Find can be opened while it loads, and takes the focus.
    find(ui.window(), FIND)
        .expect("Find in message")
        .accessible_action(&AccessibilityAction::Default);
    settle();
    assert!(email.get_find_open());
    assert!(inner_focus_exists(ui.window()));
    assert!(!focused_in(ui.window(), MESSAGE));

    // Offline, it asks for a connection.
    email.set_body_failure("unreachable".into());
    settle();
    assert!(find(ui.window(), UNREACHABLE).is_some());
    // The failure closes find, as its button hides, and the focus leaves
    // its field for the message.
    assert!(!email.get_find_open(), "find closes when the failure shows");
    assert!(
        focus_shows(ui.window()),
        "focus isn't left on the hidden field"
    );
    assert!(
        focused_in(ui.window(), MESSAGE),
        "focus goes back to the message"
    );

    // Any other failure only says the message couldn't be downloaded.
    email.set_body_failure("failed".into());
    settle();
    assert!(find(ui.window(), FAILED).is_some());
    assert!(find(ui.window(), UNREACHABLE).is_none());
    // Zoom, fit and find have no body to act on, so they're hidden, and
    // keep their place.
    let zoom_in = find(ui.window(), ZOOM_IN).expect("Zoom in");
    let place = zoom_in.geometry();
    assert_eq!(body_controls(ui.window()), [false, false, false]);

    // The button asks again for the open message, for a screen reader too.
    // The bar also holds a hidden copy of it that measures its width.
    for button in find_all(ui.window(), TRY_AGAIN) {
        button.accessible_action(&AccessibilityAction::Default);
        if !asked.borrow().is_empty() {
            break;
        }
    }
    assert_eq!(*asked.borrow(), [7]);
    settle();
    assert!(find(ui.window(), TRY_AGAIN).is_none());

    // The keyboard reaches it with Tab and presses it with Enter or Space.
    // The button goes away as it asks, and its focus goes to the message.
    for (key, times) in [
        (slint::platform::Key::Return, [7, 7].as_slice()),
        (slint::platform::Key::Space, [7, 7, 7].as_slice()),
    ] {
        email.set_body_failure("failed".into());
        settle();
        let mut reached = false;
        for _ in 0..400 {
            press(ui.window(), slint::platform::Key::Tab);
            if focused_in(ui.window(), TRY_AGAIN) {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab reaches the button");
        press(ui.window(), key);
        assert_eq!(*asked.borrow(), times);
        settle();
        assert!(find(ui.window(), TRY_AGAIN).is_none());
        assert!(
            focused_in(ui.window(), MESSAGE),
            "the button's focus goes to the message"
        );
    }

    // It failed once more, and then a sync stored the body: neither shows.
    email.set_body_failure("failed".into());
    settle();
    assert!(find(ui.window(), TRY_AGAIN).is_some());
    email.set_body_pending(false);
    settle();
    assert!(find(ui.window(), TRY_AGAIN).is_none());
    assert!(find(ui.window(), FAILED).is_none());
    // And zoom, fit and find come back where they were.
    assert_eq!(
        body_controls(ui.window()),
        [true, true, true],
        "{}",
        body_controls_on_screen(ui.window())
    );
    assert_eq!(find(ui.window(), ZOOM_IN).unwrap().geometry(), place);
    // The focus stays on the message the body now fills.
    assert!(focused_in(ui.window(), MESSAGE));
}
