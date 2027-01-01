use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { SelectableText } from "../ui/components/selectable-text.slint";

    export component SelectableTextHarness inherits Window {
        preferred-width: 240px;
        preferred-height: 200px;
        in property <string> text;
        in property <bool> compact;

        public function copy() { subject.copy(); }

        subject := SelectableText {
            x: 0px;
            y: 0px;
            width: 240px;
            height: self.preferred-height;
            text: root.text;
            compact: root.compact;
            color: black;
            font-size: 20px;
            max-lines: 3;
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

type Clipboard = Rc<RefCell<String>>;

fn harness() -> (SelectableTextHarness, Clipboard, Rc<Cell<Duration>>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    let clipboard = Clipboard::default();
    let clock = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Desktop {
        window,
        clipboard: clipboard.clone(),
        clock: clock.clone(),
    }))
    .unwrap();
    let ui = SelectableTextHarness::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(240, 200));
    ui.set_text(SUBJECT.into());
    ui.show().unwrap();
    (ui, clipboard, clock)
}

const SUBJECT: &str = "Your weekly traffic report for flectar.com and 14 more zones, \
                       with cache hit ratios, threats blocked and the top countries";

#[test]
fn copy_takes_the_selection_or_all_of_a_cut_subject() {
    let (ui, clipboard, _) = harness();

    // Nothing selected: Copy takes the whole subject, the lines past the
    // third included.
    ui.invoke_copy();
    assert_eq!(clipboard.borrow().as_str(), SUBJECT);

    // A drag along the first line selects part of it, and Copy takes only
    // that part.
    clipboard.borrow_mut().clear();
    let at = |x: f32| slint::LogicalPosition::new(x, 10.0);
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position: at(1.0),
        button: PointerEventButton::Left,
    });
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position: at(60.0) });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position: at(60.0),
        button: PointerEventButton::Left,
    });
    ui.invoke_copy();
    let copied = clipboard.borrow().clone();
    assert!(
        !copied.is_empty() && copied.len() < 20 && SUBJECT.starts_with(&copied),
        "the selection is the start of the first line, got {copied:?}"
    );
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
