//! A message opens ready to type in: a reply in its body, a forward and a
//! new message in To (#704). The main window creates its composer as it
//! opens, and a composer window has its own from the start, so both are
//! checked, on a desktop and on a phone. A message opened in place of a
//! minimized one starts there too (#1134). Cc and Bcc open ready to type in
//! as well (#1506). While a message is open, nothing behind it can be pressed,
//! and a narrow window still moves.
use i_slint_core::accessibility::AccessibleStringProperty;
use i_slint_core::item_tree::ItemRc;
use i_slint_core::items::AccessibleRole;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Key, Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, LogicalPosition, Rgb8Pixel, SharedString};
use std::{cell::RefCell, ops::ControlFlow, rc::Rc};

#[path = "../crates/i-slint-backend-android-activity/ime.rs"]
mod android_ime;
#[path = "../src/recipient_chips.rs"]
#[allow(dead_code)]
mod recipient_chips;
#[path = "../src/recipient_field.rs"]
#[allow(dead_code)]
mod recipient_field;

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { ComposeDialog } from "../ui/dialogs/compose-dialog.slint";
    import { BoundComposer, ComposerUi } from "../ui/components/composer-ui.slint";
    import { RecipientChip, RecipientChips } from "../ui/models.slint";
    export { MotionSettings } from "../ui/design-system.slint";
    export { WindowChrome } from "../ui/window-chrome.slint";
    export { ComposerUi, RecipientChip, RecipientChips }

    // The composer as the main window shows it, created as it opens, and the
    // app behind it.
    export component MainWindowComposer inherits Window {
        in property <bool> compact;
        out property <int> presses-behind;
        // Something over the message that has the keyboard.
        in property <bool> covered;
        out property <string> typed-over;
        public function take-keyboard() { over.focus(); }
        preferred-width: 1320px;
        preferred-height: 800px;

        TouchArea {
            pointer-event(event) => {
                if event.kind == PointerEventKind.down { root.presses-behind += 1; }
            }
        }

        over := FocusScope {
            width: 0px;
            height: 0px;
            key-pressed(event) => {
                root.typed-over += event.text;
                accept
            }
        }

        if ComposerUi.open : ComposeDialog {
            compact: root.compact;
            covered: root.covered;
            width: parent.width;
            height: parent.height;
        }
    }

    // The composer in a window of its own, there before it opens.
    export component OwnWindowComposer inherits Window {
        preferred-width: 820px;
        preferred-height: 700px;

        BoundComposer {
            width: parent.width;
            height: parent.height;
            windowed: true;
        }
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

/// The window `$component` on screen, and a function that draws a frame
/// of it, which runs what the last change set off.
macro_rules! shown {
    ($component:ty, $width:expr, $height:expr) => {{
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
        let ui = <$component>::new().unwrap();
        ui.window()
            .set_size(slint::PhysicalSize::new($width, $height));
        ui.global::<MotionSettings>().set_enabled(false);
        // The chips' Rust side is the app's own, so To reads as it does there.
        recipient_chips::install(&ui.global::<RecipientChips>());
        ui.show().unwrap();
        // A frame is rendered, as the app renders each one: that is when a
        // closed message's composer goes, and the next one is created anew.
        let draw = move || {
            slint::platform::update_timers_and_animations();
            window.request_redraw();
            let mut pixels = vec![Rgb8Pixel::default(); ($width * $height) as usize];
            window.draw_if_needed(|renderer| {
                renderer.render(&mut pixels, $width as usize);
            });
        };
        draw();
        (ui, draw)
    }};
}

/// A message as the app opens it, with the caret at a byte offset in its
/// body.
#[derive(Clone, Copy)]
struct Message {
    mode: &'static str,
    to: &'static str,
    body: &'static str,
    caret: usize,
}

/// Opens a message as the app does: its fields first, then the count of
/// openings, then `open`.
fn open(composer: &ComposerUi<'_>, message: Message) {
    composer.set_mode(message.mode.into());
    composer.set_to(message.to.into());
    composer.set_subject("Lunch".into());
    composer.set_body(message.body.into());
    composer.set_selection_start(message.caret as i32);
    composer.set_selection_end(message.caret as i32);
    composer.set_minimized(false);
    composer.set_maximized(false);
    composer.set_openings(composer.get_openings().wrapping_add(1));
    composer.set_open(true);
}

/// Puts the open message away as the app does, emptied and closed, with
/// no frame drawn before the next one opens.
fn put_away(composer: &ComposerUi<'_>) {
    composer.set_to("".into());
    composer.set_body("".into());
    composer.set_selection_start(0);
    composer.set_selection_end(0);
    composer.set_open(false);
}

/// Where a key typed now lands in `message`, the one open.
fn where_typed(
    composer: &ComposerUi<'_>,
    window: &slint::Window,
    draw: &impl Fn(),
    message: Message,
) -> &'static str {
    type_key(window, draw, "H");
    let (before, after) = message.body.split_at(message.caret);
    if composer.get_body() == format!("{before}H{after}") {
        "body"
    } else if composer.get_to() == format!("{}H", message.to) {
        "to"
    } else {
        "nowhere"
    }
}

/// A key typed where the focus is, with nothing clicked first.
fn type_key(window: &slint::Window, draw: &impl Fn(), key: impl Into<SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    draw();
}

/// Where typing goes in `message`: "body" at its caret, "to", or "nowhere".
/// The message closes again afterwards.
fn typing_goes_to(
    composer: &ComposerUi<'_>,
    window: &slint::Window,
    draw: &impl Fn(),
    message: Message,
) -> &'static str {
    open(composer, message);
    draw();
    let goes_to = where_typed(composer, window, draw, message);
    put_away(composer);
    draw();
    goes_to
}

const ANN: &str = "Ann <ann@example.com>";

const fn message(mode: &'static str, to: &'static str) -> Message {
    Message {
        mode,
        to,
        body: "",
        caret: 0,
    }
}

/// Replies and drafts with recipients are written in their body, at the
/// caret the message shows, and a forward or a new message starts in To. A
/// signature has no recipients and is written in its body.
const CASES: [(Message, &str); 7] = [
    (message("reply", ANN), "body"),
    (message("reply_all", ANN), "body"),
    (message("forward", ""), "to"),
    (message("new", ""), "to"),
    (message("draft", ANN), "body"),
    (message("signature", ""), "body"),
    (
        Message {
            mode: "draft",
            to: ANN,
            body: "Hello\n\n-- \nAnn",
            caret: 5,
        },
        "body",
    ),
];

/// Where typing goes in the first message of its kind a window opens, and
/// in the next one. Each runs in a thread of its own, with a new platform
/// and window, so no message opened before it decides where the focus is.
fn opened_twice(
    open_in: impl Fn(Message) -> [&'static str; 2] + Send + Sync + 'static,
) -> impl Iterator<Item = (Message, [&'static str; 2], [&'static str; 2])> {
    let open_in = std::sync::Arc::new(open_in);
    CASES.into_iter().map(move |(message, expected)| {
        let open_in = open_in.clone();
        let goes_to = std::thread::spawn(move || open_in(message)).join().unwrap();
        (message, goes_to, [expected; 2])
    })
}

fn main_window(compact: bool, message: Message) -> [&'static str; 2] {
    let (width, height) = if compact { (390, 844) } else { (1320, 800) };
    let (ui, draw) = shown!(MainWindowComposer, width, height);
    ui.set_compact(compact);
    draw();
    let composer = ui.global::<ComposerUi>();
    [(); 2].map(|()| typing_goes_to(&composer, ui.window(), &draw, message))
}

#[test]
fn android_period_and_backspace_edit_the_domain_in_to() {
    let (ui, draw) = shown!(MainWindowComposer, 390, 844);
    ui.set_compact(true);
    let composer = ui.global::<ComposerUi>();
    open(&composer, message("new", ""));
    draw();
    let address = "ann@example";
    android_ime::ImeEditState::new(address.into(), 11, 11).apply(ui.window(), true);
    draw();
    type_key(ui.window(), &draw, ".");
    assert_eq!(composer.get_to(), "ann@example.");
    type_key(ui.window(), &draw, Key::Backspace);
    assert_eq!(composer.get_to(), address);
}

#[test]
fn android_composition_keeps_the_reply_caret_before_the_signature() {
    let (ui, draw) = shown!(MainWindowComposer, 390, 844);
    ui.set_compact(true);
    let composer = ui.global::<ComposerUi>();
    // The body editor gives the selection back to its input after each edit.
    let weak = ui.as_weak();
    composer.on_edit_body(move |_, anchor, cursor, _| {
        let ui = weak.unwrap();
        let composer = ui.global::<ComposerUi>();
        composer.set_selection_start(anchor);
        composer.set_selection_end(cursor);
    });
    open(
        &composer,
        Message {
            body: "\n\n-- \nAnn",
            ..message("reply", ANN)
        },
    );
    draw();
    android_ime::ImeEditState::new("Hello\n\n-- \nAnn".into(), 5, 5).apply(ui.window(), true);
    draw();
    type_key(ui.window(), &draw, ".");
    assert_eq!(composer.get_body(), "Hello.\n\n-- \nAnn");
    assert_eq!(composer.get_selection_end(), 6);
}

#[test]
fn a_message_in_the_main_window_starts_where_it_is_written() {
    for (message, goes_to, expected) in opened_twice(|message| main_window(false, message)) {
        assert_eq!(goes_to, expected, "{} at {}", message.mode, message.caret);
    }
}

#[test]
fn a_message_on_a_phone_starts_where_it_is_written() {
    for (message, goes_to, expected) in opened_twice(|message| main_window(true, message)) {
        assert_eq!(goes_to, expected, "{} at {}", message.mode, message.caret);
    }
}

#[test]
fn a_message_in_its_own_window_starts_where_it_is_written() {
    let own_window = |message: Message| {
        let (ui, draw) = shown!(OwnWindowComposer, 820, 700);
        let composer = ui.global::<ComposerUi>();
        [(); 2].map(|()| typing_goes_to(&composer, ui.window(), &draw, message))
    };
    for (message, goes_to, expected) in opened_twice(own_window) {
        assert_eq!(goes_to, expected, "{} at {}", message.mode, message.caret);
    }
}

/// Next to its fields too, where a swipe would archive a message in the list.
#[test]
fn a_message_on_a_phone_lets_no_press_through() {
    let (ui, draw) = shown!(MainWindowComposer, 390, 844);
    ui.set_compact(true);
    draw();
    let press = |x: usize, y: usize| {
        let position = LogicalPosition::new(x as f32, y as f32);
        let button = PointerEventButton::Left;
        let before = ui.get_presses_behind();
        let window = ui.window();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerExited);
        ui.get_presses_behind() > before
    };
    assert!(press(200, 400), "the app is there");
    open(&ui.global::<ComposerUi>(), message("new", ""));
    draw();
    let through: Vec<_> = (5..844)
        .step_by(10)
        .flat_map(|y| (5..390).step_by(10).map(move |x| (x, y)))
        .filter(|&(x, y)| press(x, y))
        .collect();
    assert!(through.is_empty(), "at {through:?}");
}

/// A narrow window on the desktop has the same layout. The composer covers the
/// band that moves the window there, and its header takes over.
#[test]
fn a_message_in_a_narrow_window_has_a_title_bar() {
    let (ui, draw) = shown!(MainWindowComposer, 390, 844);
    ui.set_compact(true);
    let chrome = ui.global::<WindowChrome>();
    chrome.set_platform("linux".into());
    chrome.set_integrated(true);
    chrome.set_compact(true);
    chrome.set_window_width(390.0);
    let gestures = Rc::new(RefCell::new(Vec::new()));
    let log = gestures.clone();
    chrome.on_title_bar_gesture(move |gesture, _, _| log.borrow_mut().push(gesture.to_string()));
    open(&ui.global::<ComposerUi>(), message("new", ""));
    draw();
    let position = LogicalPosition::new(60.0, 26.0);
    let button = PointerEventButton::Left;
    for _ in 0..2 {
        let window = ui.window();
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    assert_eq!(gestures.take(), ["double"]);
    assert_eq!(ui.get_presses_behind(), 0);
}

/// A message minimized in the main window, then replaced in one go by
/// `message`, as opening another message does: `open` never reads false.
fn after_a_minimized_one(message: Message) -> [&'static str; 2] {
    let (ui, draw) = shown!(MainWindowComposer, 1320, 800);
    let composer = ui.global::<ComposerUi>();
    [(); 2].map(|()| {
        open(&composer, message);
        draw();
        composer.set_minimized(true);
        draw();
        put_away(&composer);
        open(&composer, message);
        draw();
        let goes_to = where_typed(&composer, ui.window(), &draw, message);
        composer.set_minimized(true);
        draw();
        put_away(&composer);
        draw();
        goes_to
    })
}

#[test]
fn a_message_opened_over_a_minimized_one_starts_where_it_is_written() {
    for (message, goes_to, expected) in opened_twice(after_a_minimized_one) {
        assert_eq!(goes_to, expected, "{} at {}", message.mode, message.caret);
    }
}

/// A minimized message brought back up goes on in its body, whatever it
/// started in.
#[test]
fn a_minimized_message_comes_back_in_its_body() {
    let restored = |message: Message| {
        let (ui, draw) = shown!(MainWindowComposer, 1320, 800);
        let composer = ui.global::<ComposerUi>();
        [(); 2].map(|()| {
            open(&composer, message);
            draw();
            composer.set_minimized(true);
            draw();
            composer.set_minimized(false);
            draw();
            let goes_to = where_typed(&composer, ui.window(), &draw, message);
            put_away(&composer);
            draw();
            goes_to
        })
    };
    for (message, _) in CASES {
        let goes_to = std::thread::spawn(move || restored(message))
            .join()
            .unwrap();
        assert_eq!(
            goes_to, ["body"; 2],
            "{} at {}",
            message.mode, message.caret
        );
    }
}

/// What lies over a message keeps the keyboard, both as the message opens and
/// as a minimized one comes back up. The message has it afterwards.
#[test]
fn a_message_beneath_something_waits_for_the_keyboard() {
    let goes_to = |message: Message, comes_back: bool| {
        let (ui, draw) = shown!(MainWindowComposer, 1320, 800);
        let composer = ui.global::<ComposerUi>();
        if comes_back {
            open(&composer, message);
            draw();
            composer.set_minimized(true);
            draw();
        }
        ui.set_covered(true);
        ui.invoke_take_keyboard();
        draw();
        if comes_back {
            composer.set_minimized(false);
        } else {
            open(&composer, message);
        }
        draw();
        draw();
        type_key(ui.window(), &draw, "x");
        assert_eq!(ui.get_typed_over(), "x", "{}", message.mode);
        ui.set_covered(false);
        draw();
        draw();
        where_typed(&composer, ui.window(), &draw, message)
    };
    for (message, opens_in) in CASES {
        for (comes_back, expected) in [(false, opens_in), (true, "body")] {
            let went = std::thread::spawn(move || goes_to(message, comes_back))
                .join()
                .unwrap();
            let which = format!("{}, comes back {comes_back}", message.mode);
            assert_eq!(went, expected, "{which}");
        }
    }
}

/// Clicks the button that shows or hides Cc or Bcc.
fn toggle(window: &slint::Window, draw: &impl Fn(), label: &str) {
    let root = ItemRc::new_root(WindowInner::from_pub(window).component());
    let button = root
        .visit_descendants(|item| {
            if item.accessible_role() == AccessibleRole::Button
                && item
                    .accessible_string_property(AccessibleStringProperty::Label)
                    .as_deref()
                    == Some(label)
            {
                ControlFlow::Break(item.clone())
            } else {
                ControlFlow::Continue(())
            }
        })
        .unwrap_or_else(|| panic!("no button {label}"));
    let geometry = button.geometry();
    let at = button.map_to_window(geometry.origin);
    let position = slint::LogicalPosition::new(
        at.x + geometry.width() / 2.0,
        at.y + geometry.height() / 2.0,
    );
    let button = PointerEventButton::Left;
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
    draw();
}

fn cc_and_bcc_take_the_cursor(compact: bool) {
    let (width, height) = if compact { (390, 844) } else { (1320, 800) };
    let (ui, draw) = shown!(MainWindowComposer, width, height);
    ui.set_compact(compact);
    let composer = ui.global::<ComposerUi>();
    let window = ui.window();
    let fields = || [composer.get_to(), composer.get_cc(), composer.get_bcc()].map(String::from);
    open(&composer, message("new", ""));
    draw();

    // An address typed in To is finished as the cursor leaves it.
    type_key(window, &draw, "a");
    toggle(window, &draw, "Cc");
    type_key(window, &draw, "c");
    assert_eq!(fields(), ["a", "c", ""], "Cc opened with the cursor in it");
    toggle(window, &draw, "Bcc");
    type_key(window, &draw, "b");
    assert_eq!(fields(), ["a", "c", "b"], "so did Bcc");

    // A field without the cursor leaves it where it is as it closes.
    toggle(window, &draw, "Cc");
    type_key(window, &draw, "b");
    assert_eq!(
        fields(),
        ["a", "c", "bb"],
        "Cc closed, the cursor is in Bcc"
    );
    // One with the cursor gives it back to To, and keeps what it has.
    toggle(window, &draw, "Bcc");
    type_key(window, &draw, "t");
    assert_eq!(
        fields(),
        ["a, t", "c", "bb"],
        "Bcc closed, To has the cursor"
    );

    // From the message's text the cursor goes there too, and stays there as
    // the field closes from elsewhere.
    toggle(window, &draw, "Bcc");
    type_key(window, &draw, "x");
    assert_eq!(
        fields(),
        ["a, t", "c", "bb, x"],
        "opened again, after its chip"
    );
    type_key(window, &draw, Key::Tab);
    type_key(window, &draw, "S");
    toggle(window, &draw, "Bcc");
    type_key(window, &draw, "S");
    assert_eq!(fields(), ["a, t", "c", "bb, x"], "the cursor stayed below");
}

#[test]
fn cc_and_bcc_open_with_the_cursor_in_them() {
    cc_and_bcc_take_the_cursor(false);
}

#[test]
fn cc_and_bcc_open_with_the_cursor_in_them_on_a_phone() {
    cc_and_bcc_take_the_cursor(true);
}
