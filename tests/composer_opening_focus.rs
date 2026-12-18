//! A message opens ready to type in: a reply in its body, a forward and a
//! new message in To (#704). The main window creates its composer as it
//! opens, and a composer window has its own from the start, so both are
//! checked, on a desktop and on a phone.
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, Rgb8Pixel, SharedString};
use std::rc::Rc;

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
    export { ComposerUi, RecipientChip, RecipientChips }

    // The composer as the main window shows it, created as it opens.
    export component MainWindowComposer inherits Window {
        in property <bool> compact;
        preferred-width: 1320px;
        preferred-height: 800px;

        if ComposerUi.open : ComposeDialog {
            compact: root.compact;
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

/// Opens a message as the app does: its fields first, then `open`.
fn open(composer: &ComposerUi<'_>, mode: &str, to: &str) {
    composer.set_mode(mode.into());
    composer.set_to(to.into());
    composer.set_subject("Lunch".into());
    composer.set_open(true);
}

/// A key typed where the focus is, with nothing clicked first.
fn type_key(window: &slint::Window, draw: &impl Fn(), text: &str) {
    let text = SharedString::from(text);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
    draw();
}

/// Where typing goes in a message opened in `mode`: "body", "to" or
/// "nowhere". The message closes again afterwards.
fn typing_goes_to(
    composer: &ComposerUi<'_>,
    window: &slint::Window,
    draw: &impl Fn(),
    mode: &str,
    to: &str,
) -> &'static str {
    open(composer, mode, to);
    draw();
    type_key(window, draw, "H");
    let goes_to = if composer.get_body() == "H" {
        "body"
    } else if composer.get_to() == format!("{to}H") {
        "to"
    } else {
        "nowhere"
    };
    composer.set_open(false);
    composer.set_to("".into());
    composer.set_body("".into());
    draw();
    goes_to
}

const ANN: &str = "Ann <ann@example.com>";

/// Replies are written in their body, and a forward or a new message starts
/// in To.
const CASES: [(&str, &str, &str); 4] = [
    ("reply", ANN, "body"),
    ("reply_all", ANN, "body"),
    ("forward", "", "to"),
    ("new", "", "to"),
];

/// Where typing goes in the first message of its kind a window opens, and
/// in the next one. Each runs in a thread of its own, with a new platform
/// and window, so no message opened before it decides where the focus is.
fn opened_twice(
    open_in: impl Fn(&str, &str) -> [&'static str; 2] + Send + Sync + 'static,
) -> impl Iterator<Item = (&'static str, [&'static str; 2], [&'static str; 2])> {
    let open_in = std::sync::Arc::new(open_in);
    CASES.into_iter().map(move |(mode, to, expected)| {
        let open_in = open_in.clone();
        let goes_to = std::thread::spawn(move || open_in(mode, to))
            .join()
            .unwrap();
        (mode, goes_to, [expected; 2])
    })
}

fn main_window(compact: bool, mode: &str, to: &str) -> [&'static str; 2] {
    let (width, height) = if compact { (390, 844) } else { (1320, 800) };
    let (ui, draw) = shown!(MainWindowComposer, width, height);
    ui.set_compact(compact);
    draw();
    let composer = ui.global::<ComposerUi>();
    [(); 2].map(|()| typing_goes_to(&composer, ui.window(), &draw, mode, to))
}

#[test]
fn a_message_in_the_main_window_starts_where_it_is_written() {
    for (mode, goes_to, expected) in opened_twice(|mode, to| main_window(false, mode, to)) {
        assert_eq!(goes_to, expected, "{mode}");
    }
}

#[test]
fn a_message_on_a_phone_starts_where_it_is_written() {
    for (mode, goes_to, expected) in opened_twice(|mode, to| main_window(true, mode, to)) {
        assert_eq!(goes_to, expected, "{mode}");
    }
}

#[test]
fn a_message_in_its_own_window_starts_where_it_is_written() {
    let own_window = |mode: &str, to: &str| {
        let (ui, draw) = shown!(OwnWindowComposer, 820, 700);
        let composer = ui.global::<ComposerUi>();
        [(); 2].map(|()| typing_goes_to(&composer, ui.window(), &draw, mode, to))
    };
    for (mode, goes_to, expected) in opened_twice(own_window) {
        assert_eq!(goes_to, expected, "{mode}");
    }
}
