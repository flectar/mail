//! What the area over a text that the app draws itself makes of a finger, on
//! an iPhone and elsewhere.

use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;
use slint::platform::{
    Platform, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/flectar"]
    import { TextPressArea } from "../ui/components/text-press-area.slint";
    import { TouchFeedback } from "../ui/touch-feedback.slint";
    export { TouchFeedback }

    export component Page inherits Window {
        width: 400px;
        height: 400px;
        in property <bool> as-ios;
        in property <bool> as-android;
        in property <bool> text-has-focus: true;
        in property <string> preedit-text;
        in-out property <string> told;
        TextPressArea {
            as-ios: root.as-ios;
            as-android: root.as-android;
            text-has-focus: root.text-has-focus;
            preedit-text: root.preedit-text;
            commit-preedit => { root.told += "commit "; }
            pointed(kind, at, event) => { root.told += kind + " "; }
            take-focus => { root.told += "focus "; }
            take-selection => { root.told += "selection "; }
        }
    }
}

thread_local!(static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) });

struct Phone;

impl Platform for Phone {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }

    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

/// What a finger does at `x`, and how long until it does something else.
fn finger(page: &Page, phase: TouchPhase, x: f32, then: u64) {
    late_finger(page, phase, x, 0);
    wait(then);
}

/// The same in an app that gets to it `late`.
fn late_finger(page: &Page, phase: TouchPhase, x: f32, late: u64) {
    let time = CLOCK.get() - Duration::from_millis(late);
    page.window()
        .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
            id: 0,
            position: LogicalPoint::new(x, 100.0),
            phase,
            event_time: Some(time.into()),
            history: Default::default(),
        }));
}

fn wait(time: u64) {
    CLOCK.set(CLOCK.get() + Duration::from_millis(time));
    slint::platform::update_timers_and_animations();
}

fn told(page: &Page) -> String {
    let told = page.get_told();
    page.set_told("".into());
    told.trim_end().into()
}

#[test]
fn a_held_finger_takes_the_cursor_along_on_ios_and_selects_elsewhere() {
    use TouchPhase::{Ended, Moved, Started};
    slint::platform::set_platform(Box::new(Phone)).unwrap();
    let page = Page::new().unwrap();
    page.show().unwrap();
    let weak = page.as_weak();
    page.global::<TouchFeedback>().on_since_press(move || {
        let page = weak.unwrap();
        let since = WindowInner::from_pub(page.window()).time_since_press();
        since.as_millis() as i64
    });
    let weak = page.as_weak();
    page.global::<TouchFeedback>().on_press_time(move || {
        let page = weak.unwrap();
        let time = WindowInner::from_pub(page.window()).time_of_press();
        time.map_or(0, |time| Duration::from(time).as_millis() as i64)
    });
    for (system, land, press, hold) in [
        ("another", "", "down focus", "down focus"),
        ("Android", "", "down focus", "hold focus selection"),
        ("iOS", "land", "touch focus", "touch focus"),
    ] {
        let as_ios = system == "iOS";
        page.set_as_ios(as_ios);
        page.set_as_android(system == "Android");

        finger(&page, Started, 100.0, 60);
        assert_eq!(told(&page), land);
        finger(&page, Ended, 100.0, 1000);
        assert_eq!(told(&page), format!("{press} up"));

        // On iOS a little later than the keyboard hears of it.
        finger(&page, Started, 100.0, 495);
        assert_eq!(told(&page), land);
        wait(10);
        assert_eq!(told(&page), if as_ios { "" } else { hold });
        wait(10);
        assert_eq!(told(&page), if as_ios { hold } else { "" });
        // The text input of iOS has the cursor go along.
        finger(&page, Moved, 130.0, 16);
        finger(&page, Moved, 160.0, 16);
        assert_eq!(told(&page), if as_ios { "" } else { "move move" });
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), "up");

        // In a text without the focus nothing is selected that a tap could leave alone.
        page.set_text_has_focus(false);
        for (held, elsewhere) in [(60, press), (1000, hold)] {
            let press = if as_ios { "down focus" } else { elsewhere };
            finger(&page, Started, 100.0, held);
            finger(&page, Ended, 100.0, 1000);
            assert_eq!(told(&page), format!("{land} {press} up").trim_start());
        }
        page.set_text_has_focus(true);

        // The second tap of two goes on by words everywhere.
        finger(&page, Started, 100.0, 60);
        finger(&page, Ended, 100.0, 100);
        assert_eq!(told(&page), format!("{land} {press} up").trim_start());
        finger(&page, Started, 100.0, 60);
        assert_eq!(told(&page), press);
        finger(&page, Moved, 160.0, 16);
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), "move up");
        // It has half a second from when the first one went down, however late the app gets
        // to it, and may be a little beside that.
        for (later, apart, doubles) in [
            (490, 0.0, true),
            (510, 0.0, false),
            (200, 39.0, true),
            (200, 41.0, false),
        ] {
            for late in [0, 700] {
                finger(&page, Started, 100.0, 60);
                finger(&page, Ended, 100.0, later - 60 + late);
                told(&page);
                late_finger(&page, Started, 100.0 + apart, late);
                let what = format!("{later} ms later, {apart} px beside it, {late} ms late");
                assert_eq!(told(&page), if doubles { press } else { land }, "{what}");
                finger(&page, Ended, 100.0 + apart, 1000);
                told(&page);
            }
        }

        // One that moves on before it was held doesn't touch the text.
        finger(&page, Started, 100.0, 60);
        finger(&page, Moved, 160.0, 1000);
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), format!("{land} cancel").trim_start());

        // What is being composed goes on on iOS, whose text input moves the cursor inside
        // of it. Elsewhere a tap puts it into the text, and only then the cursor.
        page.set_preedit_text("nihao".into());
        for (held, press) in [(60, press), (1000, hold)] {
            finger(&page, Started, 100.0, held);
            finger(&page, Ended, 100.0, 100);
            let commits = format!("commit {press} up");
            assert_eq!(told(&page), if as_ios { "land cancel" } else { &commits });
            wait(1000);
        }
        // So does the second one of two taps.
        for _ in 0..2 {
            finger(&page, Started, 100.0, 60);
            finger(&page, Ended, 100.0, 100);
        }
        let commits = format!("commit {press} up commit {press} up");
        let lands = "land cancel land cancel";
        assert_eq!(told(&page), if as_ios { lands } else { &commits });
        page.set_preedit_text("".into());
        wait(1000);

        // The other hand can begin to compose something while the finger is down.
        for (held, press) in [(60, press), (1000, hold)] {
            finger(&page, Started, 100.0, 60);
            page.set_preedit_text("ni".into());
            wait(held);
            finger(&page, Ended, 100.0, 1000);
            let commits = format!("commit {press} up");
            assert_eq!(told(&page), if as_ios { "land cancel" } else { &commits });
            page.set_preedit_text("".into());
        }
        finger(&page, Started, 100.0, 60);
        finger(&page, Ended, 100.0, 100);
        finger(&page, Started, 100.0, 60);
        told(&page);
        page.set_preedit_text("ni".into());
        finger(&page, Moved, 160.0, 16);
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), if as_ios { "up" } else { "move up" });
        page.set_preedit_text("".into());
        wait(1000);
    }
}
