//! What the area over a text that the app draws itself makes of a finger, on
//! an iPhone and elsewhere.

use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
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

    export component Page inherits Window {
        width: 400px;
        height: 400px;
        in property <bool> as-ios;
        in property <string> preedit-text;
        in-out property <string> told;
        TextPressArea {
            as-ios: root.as-ios;
            preedit-text: root.preedit-text;
            commit-preedit => { root.told += "commit "; }
            pointed(kind, at, event) => { root.told += kind + " "; }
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
    page.window()
        .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
            id: 0,
            position: LogicalPoint::new(x, 100.0),
            phase,
            event_time: None,
            history: Default::default(),
        }));
    wait(then);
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
    for (as_ios, land, press) in [(false, "", "down"), (true, "land", "touch")] {
        page.set_as_ios(as_ios);

        finger(&page, Started, 100.0, 60);
        assert_eq!(told(&page), land);
        finger(&page, Ended, 100.0, 1000);
        assert_eq!(told(&page), format!("{press} up"));

        // On iOS a little later than the keyboard hears of it.
        finger(&page, Started, 100.0, 495);
        assert_eq!(told(&page), land);
        wait(10);
        assert_eq!(told(&page), if as_ios { "" } else { press });
        wait(10);
        assert_eq!(told(&page), if as_ios { press } else { "" });
        // The text input of iOS has the cursor go along.
        finger(&page, Moved, 130.0, 16);
        finger(&page, Moved, 160.0, 16);
        assert_eq!(told(&page), if as_ios { "" } else { "move move" });
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), "up");

        // The second tap of two goes on by words everywhere.
        finger(&page, Started, 100.0, 60);
        finger(&page, Ended, 100.0, 100);
        assert_eq!(told(&page), format!("{land} {press} up").trim_start());
        finger(&page, Started, 100.0, 60);
        assert_eq!(told(&page), press);
        finger(&page, Moved, 160.0, 16);
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), "move up");

        // One that moves on before it was held doesn't touch the text.
        finger(&page, Started, 100.0, 60);
        finger(&page, Moved, 160.0, 1000);
        finger(&page, Ended, 160.0, 1000);
        assert_eq!(told(&page), format!("{land} cancel").trim_start());

        // What is being composed goes on on iOS, whose text input moves the cursor inside
        // of it. Elsewhere a tap puts it into the text, and only then the cursor.
        page.set_preedit_text("nihao".into());
        for held in [60, 1000] {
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
        wait(1000);

        // Farther away from it, iOS's text input puts it into the text before such a finger
        // lifts or is held. That is a finger as any other then.
        if as_ios {
            for (held, then) in [(60, 100), (495, 1000)] {
                page.set_preedit_text("nihao".into());
                finger(&page, Started, 100.0, held);
                page.set_preedit_text("".into());
                wait(held / 20);
                finger(&page, Ended, 100.0, then);
                assert_eq!(told(&page), "land touch up");
            }
            page.set_preedit_text("nihao".into());
            finger(&page, Started, 100.0, 60);
            page.set_preedit_text("".into());
            finger(&page, Ended, 100.0, 100);
            finger(&page, Started, 100.0, 60);
            assert_eq!(told(&page), "land touch up touch", "two taps");
            finger(&page, Ended, 100.0, 1000);
            told(&page);
        }
        page.set_preedit_text("".into());
    }
}
