use flectar_mail_core::mime::without_bidi_controls;
use i_slint_core::accessibility::{AccessibilityAction, AccessibleStringProperty};
use i_slint_core::input::TouchPhase;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { CopyableDiagnostic } from "../ui/components/copyable-diagnostic.slint";
    import { SelectableText } from "../ui/components/selectable-text.slint";
    export { UiDirection } from "../ui/design-system.slint";

    export component SelectableTextHarness inherits Window {
        preferred-width: 240px;
        preferred-height: 200px;
        in property <string> text;
        in property <string> display-text;
        in property <bool> compact;

        public function copy() { subject.copy(); }

        subject := SelectableText {
            x: 0px;
            y: 0px;
            width: 240px;
            height: self.preferred-height;
            text: root.text;
            display-text: root.display-text == "" ? root.text : root.display-text;
            compact: root.compact;
            color: black;
            font-size: 20px;
            max-lines: 3;
        }
    }

    export component DiagnosticHarness inherits Window {
        preferred-width: 240px;
        preferred-height: 200px;
        in property <string> text;

        CopyableDiagnostic {
            x: 0px;
            y: 0px;
            width: 240px;
            text: root.text;
            text-color: black;
            font-size: 14px;
        }
    }
}

/// A headless desktop that keeps what is copied.
struct Desktop {
    window: Rc<MinimalSoftwareWindow>,
    clipboard: Rc<RefCell<String>>,
    clock: Rc<Cell<Duration>>,
}

impl Platform for Desktop {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
    fn set_clipboard_text(&self, text: &str, _: slint::platform::Clipboard) {
        *self.clipboard.borrow_mut() = text.to_owned();
    }
    fn duration_since_start(&self) -> Duration {
        self.clock.get()
    }
}

/// The elements that a screen reader calls by this name.
fn labelled(window: &slint::Window, name: &str) -> Vec<ItemRc> {
    let mut found = Vec::new();
    ItemRc::new_root(WindowInner::from_pub(window).component()).visit_descendants(|item| {
        let label = item.accessible_string_property(AccessibleStringProperty::Label);
        if label.as_deref() == Some(name) {
            found.push(item.clone());
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

type Clipboard = Rc<RefCell<String>>;

/// The platform the next window is on, what is copied there, and its clock.
fn desktop() -> (Clipboard, Rc<Cell<Duration>>) {
    let clipboard = Clipboard::default();
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Desktop {
        window: MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer),
        clipboard: clipboard.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    (clipboard, clock)
}

fn harness() -> (SelectableTextHarness, Clipboard, Rc<Cell<Duration>>) {
    let (clipboard, clock) = desktop();
    let ui = SelectableTextHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    ui.set_text(SUBJECT.into());
    ui.show().unwrap();
    (ui, clipboard, clock)
}

const SUBJECT: &str = "Your weekly traffic report for flectar.com and 14 more zones, \
                       with cache hit ratios, threats blocked and the top countries";

/// The marks that keep the parts of an address in order are only shown.
#[test]
fn a_copy_has_no_direction_marks() {
    let (ui, clipboard, _) = harness();
    let address = "https://مثال.مصر/a%2Fb?b=1#c";
    ui.set_text(address.into());
    ui.set_display_text(format!("\u{2066}{address}\u{2069}").into());
    ui.invoke_copy();
    assert_eq!(clipboard.borrow().as_str(), address);
}

/// Neither has the copy of an error, which shows a name in it with its marks
/// until some of the text is selected.
#[test]
fn a_copied_error_has_no_direction_marks() {
    let (clipboard, _) = desktop();
    let ui = DiagnosticHarness::new().unwrap();
    ui.global::<UiDirection>()
        .on_unmarked(|text| without_bidi_controls(&text).as_ref().into());
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    for (shown, copied) in [
        (
            "Couldn't open \u{2068}עבודה (2)\u{2069}.",
            "Couldn't open עבודה (2).",
        ),
        ("Couldn't open Work.", "Couldn't open Work."),
    ] {
        ui.set_text(shown.into());
        ui.show().unwrap();
        let texts = labelled(ui.window(), shown);
        assert_eq!(texts.len(), 1, "what a screen reader says");
        labelled(ui.window(), "Copy diagnostics")[0]
            .accessible_action(&AccessibilityAction::Default);
        assert_eq!(clipboard.borrow().as_str(), copied);
    }
}

/// A cut subject stands on the side the interface starts from. One in English
/// goes on to the right on either side.
#[test]
fn copy_takes_the_selection_or_all_of_a_cut_subject() {
    let (ui, clipboard, _) = harness();
    let at = |x: f32| slint::LogicalPosition::new(x, 10.0);
    let drag = |from: f32, to: f32| {
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: at(from),
            button: PointerEventButton::Left,
        });
        ui.window()
            .dispatch_event(WindowEvent::PointerMoved { position: at(to) });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: at(to),
            button: PointerEventButton::Left,
        });
    };
    for right_to_left in [false, true] {
        i_slint_core::mirroring::set_right_to_left(right_to_left);
        ui.global::<UiDirection>().set_right_to_left(right_to_left);

        // Nothing selected: Copy takes the whole subject, the lines past the
        // third included. The click is away from the drag's start, where it
        // would make that a double click.
        drag(200.0, 200.0);
        ui.invoke_copy();
        assert_eq!(clipboard.borrow().as_str(), SUBJECT);

        // A drag along the first line selects part of it, and Copy takes only
        // that part.
        clipboard.borrow_mut().clear();
        drag(1.0, 120.0);
        ui.invoke_copy();
        let copied = clipboard.borrow().clone();
        assert!(
            !copied.is_empty() && copied.len() < 20 && SUBJECT.starts_with(&copied),
            "the selection is the start of the first line, got {copied:?}"
        );
    }
}

/// A finger that holds still opens the menu after the phone's own time, here
/// half a second. A mouse in a narrow window has a little more.
#[test]
fn a_press_held_on_a_narrow_layout_opens_the_menu() {
    let (ui, clipboard, clock) = harness();
    ui.set_compact(true);
    let at = (60.0, 10.0);
    let position = slint::LogicalPosition::new(at.0, at.1);
    let touch = |phase| {
        ui.window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(at.0, at.1),
                phase,
                event_time: None,
                history: Default::default(),
            }));
    };
    let click = |event| ui.window().dispatch_event(event);
    let button = PointerEventButton::Left;
    // The menu's first entry is Copy.
    let copied = |by_finger, held: u64| {
        if by_finger {
            touch(TouchPhase::Started);
        } else {
            click(WindowEvent::PointerMoved { position });
            click(WindowEvent::PointerPressed { position, button });
        }
        for _ in 0..held / 10 {
            clock.set(clock.get() + Duration::from_millis(10));
            slint::platform::update_timers_and_animations();
        }
        if by_finger {
            touch(TouchPhase::Ended);
        } else {
            click(WindowEvent::PointerReleased { position, button });
        }
        for key in [Key::DownArrow, Key::Return] {
            click(WindowEvent::KeyPressed { text: key.into() });
            click(WindowEvent::KeyReleased { text: key.into() });
        }
        clipboard.take() == SUBJECT
    };
    assert!(!copied(true, 480), "a finger lifted too early");
    assert!(copied(true, 520), "a finger that held still");
    assert!(!copied(false, 530), "a slow click");
    assert!(copied(false, 570), "a mouse that held still");
}
