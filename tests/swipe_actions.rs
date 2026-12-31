//! Swiping a message across a phone's list to act on it (#256), and the
//! drags that go on scrolling that list (0015 to 0017 and 0020 in
//! patches/slint-core).
use i_slint_core::input::{BackendMouseEvent, TouchPhase};
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::{AutoBool, Flickable};
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType, SoftwareRenderer},
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    cell::{Cell, RefCell},
    ops::ControlFlow,
    rc::Rc,
    time::Duration,
};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { EmailRow, MailboxRole, MailListEntry } from "../ui/models.slint";
    import { MailListPane } from "../ui/views/mail-list-pane.slint";
    import { MotionSettings } from "../ui/design-system.slint";
    export { UiDirection } from "../ui/design-system.slint";
    import { SwipeRow } from "../ui/components/swipe-row.slint";
    export { AppIcon } from "../ui/app-icon.slint";
    export { LocalMailUi } from "../ui/local-mail.slint";
    export { MailLimits } from "../ui/mail-limits.slint";
    export { MovePickerUi } from "../ui/dialogs/move-dialog.slint";
    export { SnoozeUi } from "../ui/dialogs/when-dialog.slint";
    export { SwipeSettings } from "../ui/swipe-settings.slint";
    export { TouchFeedback } from "../ui/touch-feedback.slint";

    // One row by itself.
    export component RowHarness inherits Window {
        width: 390px;
        height: 80px;
        in-out property <int> message: 7;
        in-out property <string> left: "archive";
        in-out property <string> right: "mark_read";
        // Whether the message leaves the list once acted on.
        in-out property <bool> leaves: false;
        out property <length> offset: row.offset;
        callback acted(string);
        public function open-menu() { menu.show({ x: 0px, y: 0px }); }
        init => { MotionSettings.enabled = false; }

        menu := ContextMenuArea {
            Menu {
                MenuItem { title: "Copy"; }
            }
        }

        row := SwipeRow {
            message-id: root.message;
            left-action: root.left;
            right-action: root.right;
            act(action) => {
                root.acted(action);
                return root.leaves;
            }

            TouchArea {
                x: row.offset;
                clicked => { root.acted("tap"); }
            }
        }
    }

    export component ListHarness inherits Window {
        width: 390px;
        height: 700px;
        in-out property <[EmailRow]> emails;
        in-out property <[MailListEntry]> entries;
        in-out property <bool> compact: true;
        in-out property <int> selected: 0;
        in-out property <MailboxRole> role: MailboxRole.inbox;
        in-out property <string> query;
        out property <length> scroll: pane.scroll-y;
        callback acted(int, string);
        init => { MotionSettings.enabled = false; }

        pane := MailListPane {
            width: parent.width;
            height: parent.height;
            compact: root.compact;
            emails: root.emails;
            list_entries: root.entries;
            selection-count: root.selected;
            scope_role: root.role;
            search_query: root.query;
            message_action_for_email(id, action) => { root.acted(id, action); }
            select_email(id) => { root.acted(id, "open"); }
            set_email_checked(id, on) => { root.acted(id, on ? "tick" : "untick"); }
            check_mail_in_view => { root.acted(-1, "check"); }
        }
    }

    // A list without swipes, and in it a strip that scrolls sideways, with a
    // button in front of it. A popup with a list of its own can cover the middle,
    // a text field the top, and a divider lies across the strip.
    export component ScrollHarness inherits Window {
        width: 400px;
        height: 400px;
        in property <bool> field-shown;
        in property <bool> divider-shown;
        in property <length> length: 9000px;
        out property <length> down: list.content-y;
        out property <length> aside: strip.content-x;
        out property <length> popup-down;
        out property <bool> row-hovered: row.has-hover;
        out property <bool> typing: field.has-focus;
        out property <int> caret: field.cursor-position-byte-offset;
        callback pressed(string);
        public function open-popup() { popup.show(); }
        init => { MotionSettings.enabled = false; }

        popup := PopupWindow {
            x: 100px;
            y: 100px;
            width: 200px;
            height: 200px;
            close-policy: close-on-click-outside;

            Flickable {
                content-height: 9000px;
                changed content-y => { root.popup-down = self.content-y; }
            }
        }

        list := Flickable {
            content-height: root.length;

            row := TouchArea {
                x: 0px;
                y: 0px;
                width: 400px;
                height: 200px;
                pointer-event(event) => {
                    if event.kind == PointerEventKind.down { root.pressed("row"); }
                }
            }
            strip := Flickable {
                x: 0px;
                y: 200px;
                width: 400px;
                height: 200px;
                content-width: 9000px;

                TouchArea {
                    pointer-event(event) => {
                        if event.kind == PointerEventKind.down { root.pressed("strip"); }
                    }
                }
            }
            TouchArea {
                x: 350px;
                y: 350px;
                width: 50px;
                height: 50px;
                clicked => { root.pressed("click"); }
                pointer-event(event) => {
                    if event.kind == PointerEventKind.down { root.pressed("button"); }
                }
            }
        }

        field := TextInput {
            visible: root.field-shown;
            x: 0px;
            y: 0px;
            width: 400px;
            height: 60px;
            text: "Some words to put the caret in";
        }

        // It has no use for a click.
        if root.divider-shown: TouchArea {
            x: 0px;
            y: 240px;
            width: 400px;
            height: 20px;
            moved => { root.pressed("divider"); }
        }
    }
}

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

/// A headless window with a clock the test moves, and a finger on it.
struct Screen {
    window: Rc<MinimalSoftwareWindow>,
    clock: Rc<Cell<Duration>>,
}

impl Screen {
    fn new() -> Self {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(Headless {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        Self { window, clock }
    }

    fn advance(&self, ms: u64) {
        self.clock.set(self.clock.get() + Duration::from_millis(ms));
        slint::platform::update_timers_and_animations();
        self.window.draw_if_needed(|renderer| {
            self.draw(renderer);
        });
    }

    fn draw(&self, renderer: &SoftwareRenderer) -> Vec<slint::Rgb8Pixel> {
        let size = self.window.size();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
        renderer.render(&mut pixels, size.width as usize);
        pixels
    }

    /// The colors across the screen at `y`.
    fn across(&self, y: usize) -> Vec<slint::Rgb8Pixel> {
        let width = self.window.size().width as usize;
        let mut line = Vec::new();
        self.window.request_redraw();
        self.window.draw_if_needed(|renderer| {
            line = self.draw(renderer)[y * width..][..width].to_vec();
        });
        line
    }

    fn touch(&self, position: (f32, f32), phase: TouchPhase) {
        self.touch_by(0, position, phase);
    }

    fn touch_by(&self, finger: i32, (x, y): (f32, f32), phase: TouchPhase) {
        self.window
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: finger,
                position: LogicalPoint::new(x, y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
        self.advance(16);
    }

    fn pointer(&self, event: BackendMouseEvent) {
        self.window.dispatch_event(WindowEvent::internal(event));
        self.advance(16);
    }

    /// A finger that lands at the first of `points`, passes through the
    /// others 16 ms apart, and lifts at the last one.
    fn finger(&self, points: &[(f32, f32)]) {
        self.touch(points[0], TouchPhase::Started);
        for point in &points[1..] {
            self.touch(*point, TouchPhase::Moved);
        }
        self.touch(points[points.len() - 1], TouchPhase::Ended);
    }

    /// A straight drag of `by`, in `steps` moves.
    fn drag(&self, from: (f32, f32), by: (f32, f32), steps: u16) {
        let points: Vec<_> = (0..=steps)
            .map(|step| f32::from(step) / f32::from(steps))
            .map(|part| (from.0 + by.0 * part, from.1 + by.1 * part))
            .collect();
        self.finger(&points);
    }
}

/// What a pointer sends: 0 is the mouse, 1 the first finger.
fn press(pointer: i32, (x, y): (f32, f32)) -> BackendMouseEvent {
    BackendMouseEvent::Pressed {
        position: LogicalPoint::new(x, y),
        button: PointerEventButton::Left,
        click_count: 0,
        touch_finger_id: pointer,
    }
}

fn release(pointer: i32, (x, y): (f32, f32)) -> BackendMouseEvent {
    BackendMouseEvent::Released {
        position: LogicalPoint::new(x, y),
        button: PointerEventButton::Left,
        click_count: 0,
        touch_finger_id: pointer,
    }
}

fn moved(pointer: i32, (x, y): (f32, f32)) -> BackendMouseEvent {
    BackendMouseEvent::Moved {
        position: LogicalPoint::new(x, y),
        touch_finger_id: pointer,
    }
}

/// What a harness was asked to do, in order.
#[derive(Clone, Default)]
struct Log(Rc<RefCell<Vec<String>>>);

impl Log {
    fn push(&self, entry: impl Into<String>) {
        self.0.borrow_mut().push(entry.into());
    }

    fn take(&self) -> Vec<String> {
        self.0.take()
    }
}

/// Logs what a finger feels as well.
fn feel(feedback: TouchFeedback, log: &Log) {
    let (held, begun, armed) = (log.clone(), log.clone(), log.clone());
    feedback.on_held(move || held.push("held"));
    feedback.on_begun(move || begun.push("begun"));
    feedback.on_armed(move |on| armed.push(if on { "armed" } else { "disarmed" }));
}

fn row() -> (Screen, RowHarness, Log) {
    let screen = Screen::new();
    let ui = RowHarness::new().unwrap();
    let log = Log::default();
    let acted = log.clone();
    ui.on_acted(move |action| acted.push(action));
    ui.window().set_size(slint::PhysicalSize::new(390, 80));
    ui.show().unwrap();
    screen.advance(0);
    (screen, ui, log)
}

#[test]
fn a_swipe_acts_once_the_row_let_go_has_come_far_enough() {
    let (screen, ui, log) = row();
    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((290.0, 40.0), TouchPhase::Moved);
    screen.touch((237.0, 40.0), TouchPhase::Moved);
    assert_eq!(ui.get_offset(), -55.0, "less the 8px that start a swipe");
    screen.touch((237.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0], "not far enough");
    assert_eq!(ui.get_offset(), 0.0, "the row returns");

    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((236.0, 40.0), TouchPhase::Moved);
    screen.touch((20.0, 40.0), TouchPhase::Moved);
    assert_eq!(log.take(), [""; 0], "nothing happens under the finger");
    screen.touch((20.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), ["archive"]);
    assert_eq!(ui.get_offset(), 0.0);

    screen.finger(&[(80.0, 40.0), (90.0, 40.0), (144.0, 40.0)]);
    assert_eq!(log.take(), ["mark_read"], "and the other way");
    screen.finger(&[(80.0, 40.0), (84.0, 40.0)]);
    assert_eq!(log.take(), ["tap"], "a touch that barely moves is a tap");
}

#[test]
fn a_finger_feels_whether_letting_go_of_the_row_acts() {
    let (screen, ui, log) = row();
    feel(ui.global::<TouchFeedback>(), &log);
    screen.finger(&[(80.0, 40.0), (84.0, 40.0)]);
    assert_eq!(log.take(), ["tap"]);
    screen.finger(&[(300.0, 40.0), (290.0, 40.0), (237.0, 40.0)]);
    assert_eq!(log.take(), ["begun"], "not far enough");

    screen.touch((300.0, 40.0), TouchPhase::Started);
    for x in [236.0, 150.0, 240.0, 290.0, 200.0, 20.0] {
        screen.touch((x, 40.0), TouchPhase::Moved);
    }
    assert_eq!(log.take(), ["begun", "armed", "disarmed", "armed"]);
    screen.touch((20.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), ["archive"]);

    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    screen.touch((200.0, 40.0), TouchPhase::Cancelled);
    assert_eq!(log.take(), ["begun", "armed"]);
    screen.finger(&[(80.0, 40.0), (90.0, 40.0), (140.0, 40.0)]);
    assert_eq!(log.take(), ["begun"], "each swipe starts anew");
}

#[test]
fn a_row_moved_back_or_taken_by_the_system_does_nothing() {
    let (screen, ui, log) = row();
    screen.finger(&[(300.0, 40.0), (200.0, 40.0), (280.0, 40.0)]);
    assert_eq!(log.take(), [""; 0]);

    // As when a call comes in, or the system reads its own gesture.
    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((60.0, 40.0), TouchPhase::Moved);
    assert_eq!(ui.get_offset(), -232.0);
    screen.touch((60.0, 40.0), TouchPhase::Cancelled);
    assert_eq!(log.take(), [""; 0]);
    assert_eq!(ui.get_offset(), 0.0);

    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((300.0, 40.0), TouchPhase::Cancelled);
    screen.advance(200);
    assert_eq!(log.take(), [""; 0], "nor is it a tap");
}

/// Android's own Back starts at the window's sides, and can take the finger
/// too late for a quick swipe.
#[test]
fn a_swipe_that_is_the_systems_own_does_nothing() {
    let (screen, ui, log) = row();
    ui.global::<SwipeSettings>()
        .on_starts_system_gesture(|x| !(30.0..360.0).contains(&x));
    screen.finger(&[(300.0, 40.0), (200.0, 40.0)]);
    assert_eq!(log.take(), ["archive"], "one that starts further in acts");

    screen.touch((1.0, 40.0), TouchPhase::Started);
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    assert_eq!(ui.get_offset(), 0.0, "the row stays where it is");
    screen.touch((200.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0]);
    screen.finger(&[(389.0, 40.0), (200.0, 40.0)]);
    assert_eq!(log.take(), [""; 0], "from the right side neither");
    screen.finger(&[(1.0, 40.0), (3.0, 40.0)]);
    assert_eq!(log.take(), ["tap"], "a tap there is still the app's");
}

/// Only the finger that moves the row can let it go.
#[test]
fn a_second_finger_leaves_the_row_to_the_first() {
    let (screen, ui, log) = row();
    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    for (x, phase) in [
        (100.0, TouchPhase::Started),
        (20.0, TouchPhase::Moved),
        (20.0, TouchPhase::Ended),
    ] {
        screen.touch_by(1, (x, 20.0), phase);
        assert_eq!(ui.get_offset(), -92.0);
    }
    assert_eq!(log.take(), [""; 0]);
    screen.touch((200.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), ["archive"]);
}

/// Wherever the finger that is left over goes (#1491).
#[test]
fn two_fingers_on_a_row_are_no_tap() {
    let (screen, _ui, log) = row();
    let [one, other] = [(80.0, 40.0), (300.0, 40.0)];
    for by in [0.0, 4.0, 30.0] {
        screen.touch(one, TouchPhase::Started);
        screen.touch_by(1, other, TouchPhase::Started);
        screen.touch_by(1, other, TouchPhase::Ended);
        screen.touch((one.0, one.1 + by), TouchPhase::Moved);
        screen.touch(one, TouchPhase::Ended);
        assert_eq!(log.take(), [""; 0], "{by}");
    }
    screen.finger(&[one]);
    assert_eq!(log.take(), ["tap"], "one finger still taps");
}

/// A touch beside an open menu only closes it, and the next one is a tap.
#[test]
fn two_fingers_beside_a_menu_cost_no_later_tap() {
    let (screen, ui, log) = row();
    let [one, other] = [(300.0, 40.0), (350.0, 40.0)];
    for fingers in [1, 2] {
        ui.invoke_open_menu();
        screen.advance(16);
        screen.touch(one, TouchPhase::Started);
        if fingers == 2 {
            screen.touch_by(1, other, TouchPhase::Started);
            screen.touch_by(1, other, TouchPhase::Ended);
        }
        screen.touch(one, TouchPhase::Ended);
        assert_eq!(log.take(), [""; 0], "{fingers}");
        screen.finger(&[one]);
        assert_eq!(log.take(), ["tap"], "{fingers}");
    }
}

/// On a computer with a touch screen.
#[test]
fn a_mouse_leaves_the_row_to_the_finger() {
    let (screen, ui, log) = row();
    let far = (20.0, 40.0);
    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.pointer(moved(0, far));
    assert_eq!(ui.get_offset(), 0.0, "it starts no swipe");
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    for event in [moved(0, far), release(0, far)] {
        screen.pointer(event);
        assert_eq!(ui.get_offset(), -92.0, "nor does it move the row");
    }
    assert_eq!(log.take(), [""; 0], "or let it go");
    screen.touch((200.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), ["archive"]);

    // Where the system never says that the finger lifted, a click frees the
    // row, and the next one is one again.
    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    screen.pointer(press(0, far));
    assert_eq!(ui.get_offset(), 0.0);
    screen.pointer(release(0, far));
    assert_eq!(log.take(), [""; 0]);
    screen.pointer(press(0, far));
    screen.pointer(release(0, far));
    assert_eq!(log.take(), ["tap"]);
}

/// Android and HarmonyOS report the button of a mouse as a finger as well.
#[test]
fn a_mouse_that_is_a_finger_as_well_swipes_once() {
    let (screen, ui, log) = row();
    let (from, to) = ((300.0, 40.0), (200.0, 40.0));
    for (pressed_first, released_first) in [(1, 0), (1, 1), (0, 0), (0, 1)] {
        let order = format!("{pressed_first} presses first, {released_first} lets go first");
        screen.pointer(press(pressed_first, from));
        screen.pointer(press(1 - pressed_first, from));
        for pointer in [0, 1] {
            screen.pointer(moved(pointer, to));
        }
        assert_eq!(ui.get_offset(), -92.0, "{order}");
        screen.pointer(release(released_first, to));
        screen.pointer(release(1 - released_first, to));
        assert_eq!(log.take(), ["archive"], "{order}");
        assert_eq!(ui.get_offset(), 0.0, "{order}");

        screen.pointer(press(pressed_first, from));
        screen.pointer(press(1 - pressed_first, from));
        screen.pointer(release(released_first, from));
        screen.pointer(release(1 - released_first, from));
        assert_eq!(log.take(), ["tap"], "{order}");
    }
}

/// HarmonyOS sends each finger as a press of its own.
#[test]
fn a_second_press_returns_the_row_too() {
    let (screen, ui, log) = row();
    let (from, to, other) = ((300.0, 40.0), (200.0, 40.0), (100.0, 40.0));
    screen.pointer(press(1, from));
    screen.pointer(moved(1, to));
    assert_eq!(ui.get_offset(), -92.0);
    screen.pointer(press(2, other));
    assert_eq!(ui.get_offset(), 0.0);
    screen.pointer(release(2, other));
    screen.pointer(release(1, to));
    assert_eq!(log.take(), [""; 0]);

    // Nor is the distance between two fingers one the row has moved.
    let close = (297.0, 40.0);
    screen.pointer(press(1, from));
    screen.advance(100);
    screen.pointer(press(2, other));
    screen.pointer(moved(1, close));
    assert_eq!(ui.get_offset(), 0.0);
    screen.pointer(release(2, other));
    screen.pointer(release(1, close));
    let done = log.take();
    assert!(done.iter().all(|done| done == "tap"), "{done:?}");

    // A finger that lands ends a swipe with the mouse as well.
    screen.pointer(press(0, from));
    screen.pointer(moved(0, to));
    assert_eq!(ui.get_offset(), -92.0);
    screen.pointer(press(1, other));
    assert_eq!(ui.get_offset(), 0.0);
    screen.pointer(release(1, other));
    screen.pointer(release(0, to));
    assert_eq!(log.take(), [""; 0]);
}

/// GNOME hides the mouse pointer once a finger lands, so it leaves the window.
#[test]
fn a_mouse_pointer_that_leaves_ends_no_touch() {
    let (screen, ui, log) = row();
    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.pointer(BackendMouseEvent::Exit);
    screen.touch((300.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), ["tap"]);

    screen.touch((300.0, 40.0), TouchPhase::Started);
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    screen.pointer(BackendMouseEvent::Exit);
    assert_eq!(ui.get_offset(), -92.0);
    screen.touch((200.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), ["archive"]);
}

#[test]
fn a_side_without_an_action_stays_put() {
    let (screen, ui, log) = row();
    ui.set_right("".into());
    screen.touch((80.0, 40.0), TouchPhase::Started);
    screen.touch((200.0, 40.0), TouchPhase::Moved);
    assert_eq!(ui.get_offset(), 0.0);
    screen.touch((200.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0], "nor is it a tap");
    screen.finger(&[(300.0, 40.0), (200.0, 40.0)]);
    assert_eq!(log.take(), ["archive"]);
}

/// With both swipes turned off, a drag to the side scrolls the list once it
/// has come far enough down, as it does in every other list.
#[test]
fn without_swipes_a_slanted_drag_scrolls_the_list() {
    let (screen, ui, log) = list(|_| {});
    let slant = |screen: &Screen| {
        screen.drag((60.0, 600.0), (240.0, -120.0), 8);
        screen.advance(3000);
    };
    slant(&screen);
    assert_eq!(ui.get_scroll(), 0.0, "a swipe");
    log.take();
    ui.global::<SwipeSettings>().set_left("none".into());
    ui.global::<SwipeSettings>().set_right("none".into());
    slant(&screen);
    assert!(ui.get_scroll() < -80.0, "{}", ui.get_scroll());
    assert_eq!(log.take(), [""; 0]);
}

#[test]
fn a_message_that_leaves_takes_its_row_along() {
    let (screen, ui, log) = row();
    ui.set_leaves(true);
    screen.finger(&[(300.0, 40.0), (200.0, 40.0)]);
    assert_eq!(log.take(), ["archive"]);
    assert_eq!(ui.get_offset(), -429.0, "past the edge of the list");
    // The list has the next message there.
    ui.set_message(8);
    screen.advance(16);
    assert_eq!(ui.get_offset(), 0.0);

    // An action that failed, or asks first, leaves the message in the list.
    screen.finger(&[(80.0, 40.0), (200.0, 40.0)]);
    assert_eq!(ui.get_offset(), 429.0);
    screen.advance(1000);
    screen.advance(16);
    assert_eq!(ui.get_offset(), 0.0);
}

fn list(change: impl Fn(&mut EmailRow)) -> (Screen, ListHarness, Log) {
    list_of(40, change)
}

fn list_of(messages: i32, change: impl Fn(&mut EmailRow)) -> (Screen, ListHarness, Log) {
    let screen = Screen::new();
    let ui = ListHarness::new().unwrap();
    let emails: Vec<_> = (0..messages)
        .map(|id| {
            let mut email = EmailRow {
                id,
                account_id: 1,
                sender: "Alex".into(),
                subject: format!("Message {id}").into(),
                ..Default::default()
            };
            change(&mut email);
            email
        })
        .collect();
    let entries: Vec<_> = emails
        .iter()
        .zip(0..)
        .map(|(email, email_index)| MailListEntry {
            email_index,
            email: email.clone(),
            ..Default::default()
        })
        .collect();
    ui.set_emails(ModelRc::new(VecModel::from(emails)));
    ui.set_entries(ModelRc::new(VecModel::from(entries)));
    let log = Log::default();
    let acted = log.clone();
    ui.on_acted(move |id, action| acted.push(format!("{action} {id}")));
    let moves = log.clone();
    ui.global::<MovePickerUi>()
        .on_request(move |mode, _, id| moves.push(format!("{mode} {id}")));
    let snoozes = log.clone();
    ui.global::<SnoozeUi>()
        .on_request(move |_, id| snoozes.push(format!("snooze {id}")));
    let wakes = log.clone();
    ui.global::<SnoozeUi>()
        .on_unsnooze(move |_, id| wakes.push(format!("unsnooze {id}")));
    ui.window().set_size(slint::PhysicalSize::new(390, 700));
    ui.show().unwrap();
    screen.advance(0);
    (screen, ui, log)
}

/// What a swipe to the left does with a choice made in Settings.
fn swipe_left(screen: &Screen, ui: &ListHarness, log: &Log, choice: &str) -> Option<String> {
    ui.global::<SwipeSettings>().set_left(choice.into());
    screen.drag((300.0, 400.0), (-120.0, 0.0), 6);
    // A row whose message stays is back after a second.
    screen.advance(1000);
    screen.advance(16);
    let mut done = log.take();
    assert!(done.len() <= 1, "{choice}: {done:?}");
    done.pop()
        .map(|done| done.split(' ').next().unwrap().to_owned())
}

const CHOICES: [&str; 8] = [
    "archive",
    "trash",
    "toggle_read",
    "toggle_star",
    "move",
    "snooze",
    "spam",
    "none",
];

#[test]
fn swipes_act_on_the_message_they_cross() {
    let (screen, _ui, log) = list(|_| {});
    for y in [300.0, 400.0, 500.0] {
        screen.finger(&[(200.0, y), (200.0, y)]);
        let opened = log.take().pop().unwrap();
        let id = opened.strip_prefix("open ").unwrap();
        screen.drag((300.0, y), (-120.0, 0.0), 6);
        screen.drag((80.0, y), (120.0, 0.0), 6);
        // The row an archived message leaves waits for the list, which here
        // never drops it.
        assert_eq!(log.take(), [format!("archive {id}")]);
        screen.advance(1000);
        screen.advance(16);
        // Longer under way than a press that checks the row.
        screen.drag((80.0, y), (120.0, 0.0), 80);
        assert_eq!(log.take(), [format!("mark_unread {id}")]);
    }
}

/// Slint holds a finger's press back for 100 ms, which count as well.
#[test]
fn a_held_message_is_ticked_after_the_phones_own_time() {
    let (screen, ui, log) = list(|_| {});
    let at = (200.0, 400.0);
    screen.finger(&[at, at]);
    let opened = log.take().pop().unwrap();
    let id = opened.strip_prefix("open ").unwrap();
    let feedback = ui.global::<TouchFeedback>();
    let weak = ui.as_weak();
    feedback.on_since_press(move || {
        let time = WindowInner::from_pub(weak.unwrap().window()).time_since_press();
        time.as_millis() as i64
    });
    feel(feedback, &log);
    for time in [500, 1500] {
        ui.global::<TouchFeedback>().set_hold_time(time);
        screen.touch(at, TouchPhase::Started);
        for _ in 0..time / 16 - 2 {
            screen.advance(16);
        }
        assert_eq!(log.take(), [""; 0], "before {time} ms");
        for _ in 0..4 {
            screen.advance(16);
        }
        assert_eq!(log.take(), ["held", &format!("tick {id}")]);
        screen.touch(at, TouchPhase::Ended);
        assert_eq!(log.take(), [""; 0], "lifting the finger opens nothing");
    }
}

#[test]
fn a_mouse_that_clicks_slowly_still_opens_the_message() {
    let (screen, _ui, log) = list(|_| {});
    let at = (200.0, 400.0);
    screen.pointer(press(0, at));
    for _ in 0..50 {
        screen.advance(16);
    }
    screen.pointer(release(0, at));
    let done = log.take();
    assert!(
        done.len() == 1 && done[0].starts_with("open "),
        "after 0.8 s: {done:?}"
    );
}

/// The list is the other way around from right to left, and its swipes are too.
#[test]
fn swipes_turn_around_from_right_to_left() {
    let (screen, ui, log) = list(|_| {});
    i_slint_core::mirroring::set_right_to_left(true);
    ui.global::<UiDirection>().set_right_to_left(true);
    screen.advance(16);
    screen.drag((300.0, 400.0), (-120.0, 0.0), 6);
    screen.advance(1000);
    screen.advance(16);
    screen.drag((80.0, 400.0), (120.0, 0.0), 6);
    let done = log.take();
    let [to_the_left, to_the_right] = &done[..] else {
        panic!("each swipe acts once: {done:?}");
    };
    assert!(to_the_left.starts_with("mark_unread "), "{to_the_left}");
    assert!(to_the_right.starts_with("archive "), "{to_the_right}");
}

/// The rows stand in from the screen's sides, 12px at its start and 24px at
/// its end, where the list's scroll bar is. It takes a mouse, not a finger.
#[test]
fn a_finger_beside_a_row_swipes_it_or_scrolls_the_list() {
    const BAR: f32 = 371.0;
    const SIDES: [f32; 3] = [2.0, BAR, 388.0];
    let (screen, ui, log) = list(|_| {});
    // Its whole width pulls down there.
    ui.global::<AppIcon>().set_platform("android".into());
    let y = 400.0;
    screen.finger(&[(200.0, y), (200.0, y)]);
    let opened = log.take().pop().unwrap();
    let id = opened.strip_prefix("open ").unwrap();
    for x in SIDES {
        screen.finger(&[(x, y), (x, y)]);
        assert_eq!(log.take(), [""; 0], "a tap at {x} is on no message");
    }

    // The row goes along with the finger, and what it uncovers starts where
    // the row does.
    let at_rest = screen.across(400);
    screen.touch((388.0, y), TouchPhase::Started);
    screen.touch((370.0, y), TouchPhase::Moved);
    screen.touch((280.0, y), TouchPhase::Moved);
    let aside = screen.across(400);
    assert_eq!(aside[369..], at_rest[369..], "beside the row");
    assert_ne!(aside[362], at_rest[362], "where the row was");
    screen.touch((280.0, y), TouchPhase::Ended);
    assert_eq!(log.take(), [format!("archive {id}")]);
    screen.advance(1000);
    screen.advance(16);
    assert_eq!(screen.across(400), at_rest, "the row is back");

    screen.drag((BAR, y), (-120.0, 0.0), 6);
    assert_eq!(log.take(), [format!("archive {id}")], "from the scroll bar");
    screen.advance(1000);
    screen.advance(16);
    screen.drag((2.0, y), (120.0, 0.0), 6);
    assert_eq!(log.take(), [format!("mark_unread {id}")]);

    for x in SIDES {
        let before = ui.get_scroll();
        screen.drag((x, 500.0), (0.0, -200.0), 8);
        screen.advance(3000);
        assert!(
            ui.get_scroll() < before - 100.0,
            "at {x} the list went from {before} to {}",
            ui.get_scroll()
        );
        assert_eq!(log.take(), [""; 0]);
    }
    let before = ui.get_scroll();
    screen.pointer(press(0, (BAR, 200.0)));
    screen.pointer(moved(0, (BAR, 300.0)));
    screen.pointer(release(0, (BAR, 300.0)));
    assert!(
        ui.get_scroll() < before - 100.0,
        "a mouse took the list from {before} to {}",
        ui.get_scroll()
    );
}

/// As above, where the list holds presses back, or what pulls it down does.
#[test]
fn a_mouse_that_is_a_finger_as_well_works_in_the_list() {
    let (screen, ui, log) = list(|_| {});
    // Android reports the button's release first, HarmonyOS the finger's.
    let drag = |from: (f32, f32), by: (f32, f32), rest: u64, released_first: i32| {
        screen.pointer(press(1, from));
        screen.pointer(press(0, from));
        screen.advance(rest);
        for part in [0.25, 0.5, 0.75, 1.0] {
            screen.pointer(moved(1, (from.0 + by.0 * part, from.1 + by.1 * part)));
        }
        let to = (from.0 + by.0, from.1 + by.1);
        screen.pointer(release(released_first, to));
        screen.pointer(release(1 - released_first, to));
        let done = log.take();
        screen.advance(3000);
        screen.advance(16);
        done
    };
    for place in ["at the top", "further down"] {
        for (released_first, rest) in [(0, 0), (0, 150), (1, 0), (1, 150)] {
            let case = format!("{place}, {released_first} lets go first after {rest} ms");
            let opened = drag((200.0, 400.0), (0.0, 0.0), rest, released_first);
            assert_eq!(opened.len(), 1, "{case}: {opened:?}");
            let id = opened[0].strip_prefix("open ").unwrap();
            let swiped = drag((300.0, 400.0), (-120.0, 0.0), rest, released_first);
            assert_eq!(swiped, [format!("archive {id}")], "{case}");
        }
        if place == "at the top" {
            let pulled = drag((200.0, 300.0), (0.0, 200.0), 0, 0);
            assert_eq!(pulled, ["check -1"], "a pull checks for mail");
            assert_eq!(ui.get_scroll(), 0.0);
            assert_eq!(drag((200.0, 400.0), (0.0, -200.0), 0, 0), [""; 0]);
            assert!(ui.get_scroll() < -100.0, "a drag up scrolls");
        }
    }
}

#[test]
fn a_swipe_stays_with_its_message_when_the_list_changes() {
    let (screen, ui, log) = list(|_| {});
    let entries = ui.get_entries();
    let rows: &VecModel<MailListEntry> = entries.as_any().downcast_ref().unwrap();
    let swipe_during = |change: &dyn Fn()| {
        screen.touch((300.0, 400.0), TouchPhase::Started);
        screen.touch((240.0, 400.0), TouchPhase::Moved);
        change();
        screen.advance(16);
        screen.touch((180.0, 400.0), TouchPhase::Moved);
        screen.touch((180.0, 400.0), TouchPhase::Ended);
        screen.advance(1000);
        screen.advance(16);
        log.take()
    };
    let swiped = swipe_during(&|| {});
    let id: i32 = swiped[0].strip_prefix("archive ").unwrap().parse().unwrap();

    // New mail moves every row down.
    let entry = |id| MailListEntry {
        email: EmailRow {
            id,
            account_id: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let arrive = || rows.insert(0, entry(100));
    assert_eq!(swipe_during(&arrive), [format!("archive {id}")]);

    // Another device files the message first.
    let above = id - 1;
    let gone = || {
        let at = rows.iter().position(|row| row.email.id == above).unwrap();
        rows.remove(at);
    };
    assert_eq!(swipe_during(&gone), [""; 0]);

    // Another mailbox shows.
    let replaced = || rows.set_vec((200..220).map(entry).collect::<Vec<_>>());
    assert_eq!(swipe_during(&replaced), [""; 0]);
}

#[test]
fn each_choice_does_what_it_says() {
    let (screen, ui, log) = list(|row| row.unread = true);
    let done = CHOICES.map(|choice| swipe_left(&screen, &ui, &log, choice));
    let done = done.each_ref().map(|done| done.as_deref().unwrap_or("-"));
    let expected = [
        "archive",
        "trash",
        "mark_read",
        "star",
        "move",
        "snooze",
        "spam",
        "-",
    ];
    assert_eq!(done, expected);
}

/// What each choice does in a list.
fn all_choices(screen: &Screen, ui: &ListHarness, log: &Log) -> String {
    CHOICES
        .map(|choice| swipe_left(screen, ui, log, choice).unwrap_or("-".into()))
        .join(" ")
}

#[test]
fn swipes_do_nothing_where_their_action_has_no_use() {
    let (screen, ui, log) = list(|row| row.starred = true);
    let done = |role| {
        ui.set_role(role);
        all_choices(&screen, &ui, &log)
    };
    use MailboxRole as Role;
    let filed = "trash mark_unread unstar move snooze spam -";
    assert_eq!(done(Role::Inbox), format!("archive {filed}"));
    assert_eq!(done(Role::Starred), format!("archive {filed}"));
    assert_eq!(done(Role::Archive), format!("- {filed}"));
    assert_eq!(done(Role::Sent), format!("- {filed}"));
    assert_eq!(
        done(Role::Snoozed),
        "archive trash mark_unread unstar move unsnooze spam -"
    );
    assert_eq!(
        done(Role::Spam),
        "- trash mark_unread unstar move snooze - -"
    );
    assert_eq!(
        done(Role::Trash),
        "- trash mark_unread unstar move snooze spam -"
    );
    assert_eq!(done(Role::Drafts), "- trash - - - - - -");
    assert_eq!(done(Role::Scheduled), "- trash - - - - - -");

    // Mail with a label, and mail in a folder of the user's own.
    assert_eq!(done(Role::None), format!("archive {filed}"));
    ui.global::<SwipeSettings>().set_own_folder(true);
    assert_eq!(done(Role::None), format!("archive {filed}"));
    ui.global::<SwipeSettings>().set_own_folder(false);

    // Mail kept on this device.
    ui.global::<LocalMailUi>().set_account_id(1);
    assert_eq!(done(Role::Inbox), "- trash mark_unread unstar move - - -");
}

/// In a shared mailbox, a folder can keep its mail as it is.
#[test]
fn swipes_do_nothing_that_a_messages_folder_does_not_allow() {
    let (screen, ui, log) = list(|_| {});
    let done = |limits: MailLimits| {
        let entries = ui.get_entries();
        let entries = entries.iter().map(|mut entry| {
            entry.email.limits = limits.clone();
            entry
        });
        ui.set_entries(ModelRc::new(VecModel::from_iter(entries)));
        all_choices(&screen, &ui, &log)
    };
    let free = MailLimits::default();
    let read_only = MailLimits {
        no_archive: true,
        no_spam: true,
        no_trash: true,
        no_moving: true,
        no_marking: true,
        no_starring: true,
        ..free.clone()
    };
    let stays = MailLimits {
        no_marking: false,
        no_starring: false,
        ..read_only.clone()
    };
    let only_leaves = MailLimits {
        no_marking: true,
        no_starring: true,
        ..free.clone()
    };
    assert_eq!(done(stays.clone()), "- - mark_unread star - snooze - -");
    assert_eq!(done(only_leaves), "archive trash - - move snooze spam -");
    assert_eq!(done(read_only), "- - - - - snooze - -");

    // A swipe deletes mail in Trash for good, in Trash and where a search
    // finds it.
    let in_trash = |limits| MailLimits {
        no_trash: true,
        deletes_for_good: true,
        ..limits
    };
    assert_eq!(done(in_trash(stays)), "- - mark_unread star - snooze - -");
    let deletes = "delete_permanently mark_unread star move snooze spam -";
    assert_eq!(done(in_trash(free.clone())), format!("archive {deletes}"));
    ui.set_role(MailboxRole::Trash);
    assert_eq!(done(in_trash(free)), format!("- {deletes}"));
}

#[test]
fn gmails_folders_are_labels_that_mail_in_the_inbox_can_have() {
    let (screen, ui, log) = list(|row| row.account_uses_labels = true);
    ui.set_role(MailboxRole::None);
    ui.global::<SwipeSettings>().set_own_folder(true);
    let done = swipe_left(&screen, &ui, &log, "archive");
    assert_eq!(done.as_deref(), Some("archive"));
}

#[test]
fn a_search_finds_mail_from_everywhere_wherever_it_is_typed() {
    let (screen, ui, log) = list(|_| {});
    ui.set_query("alex".into());
    use MailboxRole as Role;
    for role in [Role::Inbox, Role::Archive, Role::Trash, Role::Drafts] {
        ui.set_role(role);
        assert_eq!(
            all_choices(&screen, &ui, &log),
            "archive trash mark_unread star move snooze spam -",
            "{role:?}"
        );
    }
    ui.set_role(Role::None);
    ui.global::<SwipeSettings>().set_own_folder(true);
    let done = swipe_left(&screen, &ui, &log, "archive");
    assert_eq!(done.as_deref(), Some("archive"));
}

#[test]
fn rows_stay_put_while_selecting_and_in_wide_windows() {
    let (screen, ui, log) = list(|_| {});
    ui.set_selected(1);
    assert_eq!(swipe_left(&screen, &ui, &log, "archive"), None);
    ui.set_selected(0);
    ui.set_compact(false);
    screen.advance(16);
    screen.drag((300.0, 400.0), (-120.0, 0.0), 6);
    assert!(!log.take().iter().any(|done| done.starts_with("archive")));
}

#[test]
fn a_drag_along_the_list_scrolls_it_even_if_it_starts_sideways() {
    let (screen, ui, log) = list(|_| {});
    screen.finger(&[
        (200.0, 500.0),
        (209.0, 495.0),
        (211.0, 455.0),
        (213.0, 380.0),
        (214.0, 300.0),
    ]);
    assert_eq!(log.take(), [""; 0]);
    assert!(ui.get_scroll() < -100.0, "{}", ui.get_scroll());
}

/// Two fingers open no message and select none, whichever lifts first (#1491).
#[test]
fn two_fingers_on_the_list_click_nothing() {
    let (screen, ui, log) = list(|_| {});
    let places = [(200.0, 300.0), (200.0, 500.0)];
    let at = |finger: usize, phase| screen.touch_by(finger as i32, places[finger], phase);
    // In a wide window, a message opens once it is pressed, and the list holds
    // that back for 100 ms.
    for (compact, apart) in [(true, 0), (true, 150), (false, 0)] {
        ui.set_compact(compact);
        screen.advance(16);
        for (first, last) in [(0, 1), (1, 0)] {
            at(0, TouchPhase::Started);
            screen.advance(apart);
            at(1, TouchPhase::Started);
            at(first, TouchPhase::Ended);
            // Longer than it takes to select a message.
            screen.advance(1100);
            at(last, TouchPhase::Ended);
            let case = format!("compact {compact}, {apart} ms apart, {first} first");
            assert_eq!(log.take(), [""; 0], "{case}");
        }
        at(0, TouchPhase::Started);
        at(0, TouchPhase::Ended);
        assert_eq!(log.take().len(), 1, "one finger still opens a message");
    }

    // Nothing takes a drag to the side there.
    at(0, TouchPhase::Started);
    at(1, TouchPhase::Started);
    at(0, TouchPhase::Ended);
    screen.touch_by(1, (240.0, 500.0), TouchPhase::Moved);
    screen.advance(1100);
    screen.touch_by(1, (240.0, 500.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0]);
}

/// The other finger neither stops the list nor throws it on, and the message
/// under the first one stays closed (#1491).
#[test]
fn a_scroll_goes_on_when_another_finger_touches_the_list() {
    let (screen, ui, log) = list(|_| {});
    screen.touch((200.0, 600.0), TouchPhase::Started);
    screen.touch((200.0, 560.0), TouchPhase::Moved);
    let scroll = ui.get_scroll();
    assert_eq!(scroll, -32.0, "less the 8px that start it");
    screen.touch_by(1, (300.0, 300.0), TouchPhase::Started);
    screen.touch_by(1, (300.0, 300.0), TouchPhase::Ended);
    screen.advance(100);
    assert_eq!(ui.get_scroll(), scroll);
    screen.touch((200.0, 500.0), TouchPhase::Moved);
    assert_eq!(ui.get_scroll(), scroll - 60.0);
    screen.advance(100);
    screen.touch((200.0, 500.0), TouchPhase::Ended);
    screen.advance(1100);
    assert_eq!(ui.get_scroll(), scroll - 60.0);
    assert_eq!(log.take(), [""; 0]);
}

/// As with two thumbs that take turns.
#[test]
fn a_finger_that_is_left_over_can_scroll_and_swipe() {
    let (screen, ui, log) = list(|_| {});
    screen.touch((100.0, 600.0), TouchPhase::Started);
    screen.touch((100.0, 500.0), TouchPhase::Moved);
    screen.touch_by(1, (300.0, 600.0), TouchPhase::Started);
    screen.advance(100);
    screen.touch((100.0, 500.0), TouchPhase::Ended);
    let scroll = ui.get_scroll();
    screen.touch_by(1, (300.0, 594.0), TouchPhase::Moved);
    assert_eq!(ui.get_scroll(), scroll);
    screen.touch_by(1, (300.0, 540.0), TouchPhase::Moved);
    assert_eq!(ui.get_scroll(), scroll - 52.0, "less the 8px that start it");
    screen.advance(100);
    screen.touch_by(1, (300.0, 540.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0]);

    screen.touch((100.0, 300.0), TouchPhase::Started);
    screen.touch_by(1, (300.0, 400.0), TouchPhase::Started);
    screen.touch((100.0, 300.0), TouchPhase::Ended);
    screen.touch_by(1, (180.0, 400.0), TouchPhase::Moved);
    screen.touch_by(1, (180.0, 400.0), TouchPhase::Ended);
    let done = log.take();
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0].starts_with("archive "), "{done:?}");
}

/// Nothing scrolls there, so the press only comes once the finger lifts.
#[test]
fn a_quick_flick_over_a_short_list_opens_nothing() {
    let (screen, ui, log) = list_of(5, |_| {});
    for query in ["", "alex"] {
        ui.set_query(query.into());
        screen.advance(16);
        screen.drag((200.0, 300.0), (0.0, -150.0), 3);
        assert_eq!(log.take(), [""; 0], "{query}");
        screen.finger(&[(200.0, 300.0), (204.0, 304.0)]);
        assert_eq!(log.take().len(), 1, "{query}");
    }
}

/// Pressing a message in a wide window opens it.
#[test]
fn a_quick_drag_that_starts_sideways_opens_nothing_in_a_wide_window() {
    let (screen, ui, log) = list(|_| {});
    ui.set_compact(false);
    screen.advance(16);
    screen.finger(&[
        (200.0, 500.0),
        (209.0, 496.0),
        (214.0, 470.0),
        (216.0, 380.0),
    ]);
    assert_eq!(log.take(), [""; 0]);
    assert!(ui.get_scroll() < -50.0, "{}", ui.get_scroll());
}

fn scrolling() -> (Screen, ScrollHarness, Log) {
    let screen = Screen::new();
    let ui = ScrollHarness::new().unwrap();
    let log = Log::default();
    let pressed = log.clone();
    ui.on_pressed(move |place| pressed.push(place));
    ui.window().set_size(slint::PhysicalSize::new(400, 400));
    ui.show().unwrap();
    screen.advance(0);
    (screen, ui, log)
}

#[test]
fn a_press_is_held_back_as_long_while_nothing_takes_the_drag() {
    let (screen, ui, log) = scrolling();
    screen.touch((200.0, 100.0), TouchPhase::Started);
    screen.touch((215.0, 102.0), TouchPhase::Moved);
    screen.touch((230.0, 104.0), TouchPhase::Moved);
    assert_eq!(log.take(), [""; 0], "the list may still scroll");
    screen.touch((232.0, 40.0), TouchPhase::Moved);
    assert_eq!(ui.get_down(), -52.0, "less the 8px that start it");
    screen.touch((232.0, 40.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0]);
}

#[test]
fn a_held_press_still_arrives_after_its_delay() {
    let (screen, _ui, log) = scrolling();
    screen.touch((200.0, 100.0), TouchPhase::Started);
    screen.touch((230.0, 100.0), TouchPhase::Moved);
    screen.advance(50);
    assert_eq!(log.take(), [""; 0]);
    screen.advance(50);
    assert_eq!(log.take(), ["row"]);
}

/// The strip behind the button could take the drag, but not the press.
#[test]
fn a_press_on_a_button_in_front_of_a_list_is_held_back_as_long() {
    let (screen, ui, log) = scrolling();
    screen.touch((380.0, 370.0), TouchPhase::Started);
    screen.touch((360.0, 372.0), TouchPhase::Moved);
    assert_eq!(log.take(), [""; 0]);
    screen.advance(100);
    assert_eq!(log.take(), ["button"]);
    assert_eq!(ui.get_aside(), 0.0);
}

#[test]
fn a_list_that_loses_its_drag_stays_where_it_is() {
    let (screen, ui, _log) = scrolling();
    screen.touch((380.0, 300.0), TouchPhase::Started);
    for x in [360.0, 340.0, 320.0] {
        screen.touch((x, 300.0), TouchPhase::Moved);
    }
    assert_eq!(ui.get_aside(), -52.0, "less the 8px that start it");
    screen.touch((320.0, 200.0), TouchPhase::Moved);
    screen.touch((320.0, 160.0), TouchPhase::Moved);
    assert!(ui.get_down() < -80.0, "{}", ui.get_down());
    assert_eq!(ui.get_aside(), -52.0);
    // The system takes the touch, as when it goes to the home screen.
    screen.touch((320.0, 160.0), TouchPhase::Cancelled);
    let down = ui.get_down();
    screen.advance(3000);
    assert_eq!((ui.get_down(), ui.get_aside()), (down, -52.0));
}

/// The inner one gets its press late, but with the time of the touch.
#[test]
fn a_flick_moves_an_inner_list_as_far_as_an_outer_one() {
    let (screen, ui, log) = scrolling();
    let flick = [0.0, -20.0, -70.0, -120.0];
    screen.finger(&flick.map(|x| (380.0 + x, 300.0)));
    screen.advance(3000);
    let aside = ui.get_aside();
    assert!(aside < -200.0, "{aside}");
    assert_eq!(ui.get_down(), 0.0);

    screen.finger(&flick.map(|y| (200.0, 380.0 + y)));
    screen.advance(3000);
    assert_eq!(ui.get_down(), aside);
    assert_eq!(ui.get_aside(), aside);
    assert_eq!(log.take(), [""; 0]);
}

/// The list gets its press late, with the time when the other finger lifted.
#[test]
fn a_finger_that_is_left_over_flicks_as_far_as_one_alone() {
    let (screen, ui, log) = scrolling();
    let flick = [0.0, -20.0, -70.0, -120.0].map(|y| (200.0, 380.0 + y));
    screen.finger(&flick);
    screen.advance(3000);
    let alone = ui.get_down();
    assert!(alone < -200.0, "{alone}");

    screen.touch(flick[0], TouchPhase::Started);
    screen.touch_by(1, (100.0, 100.0), TouchPhase::Started);
    screen.touch_by(1, (100.0, 100.0), TouchPhase::Ended);
    for point in &flick[1..] {
        screen.touch(*point, TouchPhase::Moved);
    }
    screen.touch(flick[3], TouchPhase::Ended);
    screen.advance(3000);
    let left_over = ui.get_down() - alone;
    assert!((left_over - alone).abs() < 0.1, "{left_over} and {alone}");
    assert_eq!(log.take(), [""; 0]);
}

/// Its press would close the popup as well.
#[test]
fn a_finger_that_is_left_over_scrolls_nothing_behind_a_popup() {
    let (screen, ui, _log) = scrolling();
    ui.invoke_open_popup();
    screen.advance(16);
    // In the popup, and beside it.
    for (x, down) in [(150.0, -52.0), (50.0, 0.0)] {
        screen.touch((250.0, 250.0), TouchPhase::Started);
        screen.touch_by(1, (x, 250.0), TouchPhase::Started);
        screen.touch((250.0, 250.0), TouchPhase::Ended);
        let before = ui.get_popup_down();
        screen.touch_by(1, (x, 190.0), TouchPhase::Moved);
        assert_eq!(ui.get_popup_down() - before, down);
        screen.advance(100);
        screen.touch_by(1, (x, 190.0), TouchPhase::Ended);
        assert_eq!(ui.get_down(), 0.0);
    }
    let before = ui.get_popup_down();
    screen.drag((250.0, 250.0), (0.0, -60.0), 4);
    assert!(ui.get_popup_down() < before, "it is still open");
}

/// Nor does it put the caret into a text field or scroll what is behind it.
#[test]
fn a_finger_that_is_left_over_leaves_a_text_field_alone() {
    let (screen, ui, _log) = scrolling();
    ui.set_field_shown(true);
    screen.advance(16);
    screen.touch((200.0, 300.0), TouchPhase::Started);
    screen.touch_by(1, (100.0, 10.0), TouchPhase::Started);
    screen.touch((200.0, 300.0), TouchPhase::Ended);
    screen.touch_by(1, (100.0, 50.0), TouchPhase::Moved);
    screen.touch_by(1, (100.0, 50.0), TouchPhase::Ended);
    assert_eq!((ui.get_caret(), ui.get_typing()), (0, false));
    assert_eq!(ui.get_down(), 0.0);

    screen.finger(&[(100.0, 10.0)]);
    assert!(ui.get_caret() > 0 && ui.get_typing(), "one finger does");
}

#[test]
fn a_finger_that_is_left_over_moves_no_divider() {
    let (screen, ui, log) = scrolling();
    ui.set_divider_shown(true);
    screen.advance(16);
    screen.touch((200.0, 100.0), TouchPhase::Started);
    screen.touch_by(1, (100.0, 250.0), TouchPhase::Started);
    screen.touch((200.0, 100.0), TouchPhase::Ended);
    screen.touch_by(1, (100.0, 200.0), TouchPhase::Moved);
    screen.touch_by(1, (100.0, 200.0), TouchPhase::Ended);
    assert_eq!(log.take(), [""; 0]);
    assert_eq!(ui.get_down(), 0.0);

    screen.finger(&[(100.0, 250.0), (100.0, 200.0)]);
    assert_eq!(log.take(), ["divider"], "one finger does");
}

/// On X11 the mouse moves with a finger. Nothing looks pointed at once all
/// fingers are gone.
#[test]
fn a_finger_that_is_left_over_leaves_no_hover() {
    let (screen, ui, _log) = scrolling();
    screen.touch((200.0, 100.0), TouchPhase::Started);
    screen.touch_by(1, (200.0, 300.0), TouchPhase::Started);
    screen.touch_by(1, (200.0, 300.0), TouchPhase::Ended);
    screen.pointer(moved(0, (204.0, 100.0)));
    assert!(ui.get_row_hovered());
    screen.touch((204.0, 100.0), TouchPhase::Ended);
    assert!(!ui.get_row_hovered());
}

/// The row between them would see no end of it.
#[test]
fn two_fingers_that_move_apart_leave_no_hover() {
    let (screen, ui, _log) = scrolling();
    screen.touch((200.0, 100.0), TouchPhase::Started);
    screen.touch_by(1, (200.0, 130.0), TouchPhase::Started);
    for y in [150.0, 170.0] {
        screen.touch_by(1, (200.0, y), TouchPhase::Moved);
        assert!(!ui.get_row_hovered());
    }
    screen.touch_by(1, (200.0, 170.0), TouchPhase::Ended);
    screen.touch((200.0, 100.0), TouchPhase::Ended);
    assert!(!ui.get_row_hovered());
}

/// The mouse still points at what it is over.
#[test]
fn a_pinch_on_a_trackpad_keeps_the_hover() {
    let (screen, ui, _log) = scrolling();
    screen.pointer(moved(0, (200.0, 100.0)));
    for phase in [TouchPhase::Started, TouchPhase::Moved, TouchPhase::Ended] {
        screen.pointer(BackendMouseEvent::PinchGesture {
            position: LogicalPoint::new(200.0, 100.0),
            delta: 0.1,
            phase,
        });
    }
    assert!(ui.get_row_hovered());
}

/// As when a click on the tray icon hides it. No event ends the touches then.
#[test]
fn a_window_that_was_hidden_under_fingers_takes_a_tap() {
    let (screen, ui, log) = scrolling();
    for (fingers, pressed) in [(1, vec!["strip"]), (2, vec![])] {
        for finger in 0..fingers {
            screen.touch_by(finger, (200.0, 300.0), TouchPhase::Started);
        }
        screen.advance(150);
        screen.advance(150);
        assert_eq!(log.take(), pressed);
        ui.hide().unwrap();
        ui.show().unwrap();
        screen.advance(16);
        screen.finger(&[(200.0, 100.0)]);
        assert_eq!(log.take(), ["row"]);
    }
}

/// It stops a gliding list where the last frame showed it, and takes it along.
#[test]
fn a_finger_that_is_left_over_stops_a_gliding_list() {
    let (screen, ui, log) = scrolling();
    screen.touch((100.0, 380.0), TouchPhase::Started);
    screen.touch((100.0, 222.0), TouchPhase::Moved);
    screen.advance(100);
    screen.touch((100.0, 222.0), TouchPhase::Ended);
    assert_eq!(ui.get_down(), -150.0);

    // A flick back to the top, with another finger on the strip that would
    // scroll sideways.
    screen.touch((100.0, 100.0), TouchPhase::Started);
    screen.touch((100.0, 125.0), TouchPhase::Moved);
    screen.touch_by(1, (300.0, 150.0), TouchPhase::Started);
    screen.touch((100.0, 180.0), TouchPhase::Moved);
    screen.touch((100.0, 180.0), TouchPhase::Ended);
    let shown = ui.get_down();
    // The next frame takes long.
    let late = screen.clock.get() + Duration::from_millis(150);
    screen.clock.set(late);
    screen.touch_by(1, (260.0, 150.0), TouchPhase::Moved);
    assert!((ui.get_down() - shown).abs() < 0.1, "{}", ui.get_down());
    screen.touch_by(1, (260.0, 130.0), TouchPhase::Moved);
    let along = ui.get_down() - shown;
    assert!((along + 20.0).abs() < 0.1, "{along}");
    screen.advance(200);
    screen.touch_by(1, (260.0, 130.0), TouchPhase::Ended);
    assert_eq!(ui.get_aside(), 0.0);
    assert_eq!(log.take(), [""; 0]);
}

/// The list goes back from beyond its end, as on an iPhone, and the strip that
/// would scroll sideways gives way to the row above it.
#[test]
fn a_finger_that_is_left_over_presses_nothing_that_moves_under_it() {
    let (screen, ui, log) = scrolling();
    ui.set_length(500.0);
    ItemRc::new_root(WindowInner::from_pub(ui.window()).component()).visit_descendants(|item| {
        if let Some(list) = item.downcast::<Flickable>() {
            list.as_pin_ref().set_physics(AutoBool::On, AutoBool::On);
        }
        ControlFlow::<()>::Continue(())
    });
    let strip = || 200.0 + ui.get_down();
    screen.touch((100.0, 380.0), TouchPhase::Started);
    screen.touch((100.0, 280.0), TouchPhase::Moved);
    screen.touch((100.0, 180.0), TouchPhase::Moved);
    screen.touch_by(1, (300.0, 80.0), TouchPhase::Started);
    screen.advance(100);
    screen.touch((100.0, 180.0), TouchPhase::Ended);
    assert!(strip() < 80.0, "{}", strip());
    // The next frame takes long.
    let late = screen.clock.get() + Duration::from_millis(400);
    screen.clock.set(late);
    screen.touch_by(1, (260.0, 80.0), TouchPhase::Moved);
    assert!(strip() > 80.0, "{}", strip());
    screen.advance(200);
    screen.touch_by(1, (260.0, 80.0), TouchPhase::Ended);
    assert_eq!(ui.get_aside(), 0.0);
    assert_eq!(log.take(), [""; 0]);
}

/// A flick is over before the 100 ms a list holds a press back to see
/// whether it scrolls.
#[test]
fn a_flick_from_the_top_scrolls_the_list_and_opens_nothing() {
    let (screen, ui, log) = list(|_| {});
    screen.drag((200.0, 500.0), (0.0, -200.0), 3);
    assert_eq!(log.take(), [""; 0]);
    assert!(ui.get_scroll() < -100.0, "{}", ui.get_scroll());
}

#[test]
fn a_swipe_that_drifts_down_from_the_top_is_no_pull() {
    let (screen, ui, log) = list(|_| {});
    screen.drag((80.0, 300.0), (160.0, 100.0), 3);
    let done = log.take();
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(done[0].starts_with("mark_unread "), "{done:?}");
    assert_eq!(ui.get_scroll(), 0.0);
    screen.drag((200.0, 300.0), (0.0, 200.0), 8);
    assert_eq!(log.take(), ["check -1"], "straight down still checks");
}

/// On a computer a narrow window's list can be pulled down as well.
#[test]
fn a_mouse_drags_the_scroll_bar_down_from_the_top() {
    let (screen, ui, log) = list(|_| {});
    let drag = |x: f32, down: &[f32]| {
        screen.pointer(press(0, (x, 150.0)));
        for y in down {
            screen.pointer(moved(0, (x, 150.0 + y)));
        }
    };
    drag(200.0, &[20.0, 100.0, 200.0]);
    screen.pointer(release(0, (200.0, 350.0)));
    assert_eq!(log.take(), ["check -1"]);
    assert_eq!(ui.get_scroll(), 0.0);

    drag(371.0, &[20.0, 150.0]);
    assert!(ui.get_scroll() < -100.0, "{}", ui.get_scroll());
    screen.pointer(moved(0, (371.0, 150.0)));
    assert_eq!(ui.get_scroll(), 0.0, "the thumb stays under the mouse");
    screen.pointer(release(0, (371.0, 150.0)));
    assert_eq!(log.take(), [""; 0]);
}
