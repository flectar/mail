//! A menu that the system shows opens on the press, as in its own apps. A finger that rests on one
//! in a page that scrolls may still want to scroll, so that menu opens as the finger lifts
//! (`opens-at-press` in ui/touch-feedback.slint).
use i_slint_core::input::TouchPhase;
use i_slint_core::lengths::LogicalPoint;
use i_slint_core::platform::InternalEvent;
use i_slint_core::window::WindowInner;
use slint::platform::{
    Platform, PointerEventButton, WindowAdapter, WindowEvent,
    software_renderer::{MinimalSoftwareWindow, RepaintBufferType},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{cell::Cell, rc::Rc, time::Duration};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(look) = "ui/looks/apple"]
    import { Button } from "../ui/components/button.slint";
    import { IconButton } from "../ui/components/controls.slint";
    import { MenuButton } from "../ui/components/menu-button.slint";
    import { Select } from "../ui/components/select.slint";
    export { MenuAnswer, SystemMenus } from "../ui/looks/apple/system-menu.slint";
    export { TouchFeedback } from "../ui/touch-feedback.slint";

    // Each control that opens a menu, 50 px apart.
    component Controls inherits Rectangle {
        callback opens;

        height: 200px;
        Select { x: 0px; y: 0px; width: 100px; model: ["One", "Two"]; }
        MenuButton { x: 0px; y: 50px; width: 100px; text: "Two"; entries: [{ id: "one", title: "One" }]; }
        Button { x: 0px; y: 100px; width: 100px; text: "Three"; opens-menu: true; clicked => { root.opens(); } }
        IconButton { x: 0px; y: 150px; label: "Four"; opens-menu: true; clicked => { root.opens(); } }
    }

    export component Page inherits Window {
        width: 200px;
        height: 400px;
        out property <length> scrolled: -page.content-y;
        callback opens;
        public function back-to-the-top() { page.content-y = 0px; }

        page := Flickable {
            y: 0px;
            height: 200px;
            content-height: 600px;
            mouse-drag-pan-enabled: false;
            Controls { y: 0px; opens => { root.opens(); } }
        }
        Controls { y: 200px; opens => { root.opens(); } }
    }
}

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::ZERO) };
    static OPENED: Cell<i32> = const { Cell::new(0) };
}

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
    fn duration_since_start(&self) -> Duration {
        CLOCK.get()
    }
}

fn wait(milliseconds: u64) {
    for _ in 0..milliseconds.div_ceil(10) {
        CLOCK.set(CLOCK.get() + Duration::from_millis(10));
        slint::platform::update_timers_and_animations();
    }
}

impl Page {
    fn finger(&self, phase: TouchPhase, y: f32) {
        self.window()
            .dispatch_event(WindowEvent::internal(InternalEvent::Touch {
                id: 0,
                position: LogicalPoint::new(15., y),
                phase,
                event_time: None,
                history: Default::default(),
            }));
    }

    /// How many menus opened since the last call. They close again.
    fn opened(&self) -> i32 {
        const MENU: i32 = 1;
        for menu in [MENU, 0] {
            self.global::<SystemMenus>().set_answer(MenuAnswer {
                menu,
                ..Default::default()
            });
            wait(500);
        }
        OPENED.take()
    }
}

#[test]
fn a_finger_that_scrolls_opens_no_menu() {
    use TouchPhase::{Ended, Moved, Started};
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let page = Page::new().unwrap();
    let menus = page.global::<SystemMenus>();
    menus.set_live(true);
    menus.on_show(|_| {
        OPENED.set(OPENED.get() + 1);
        ModelRc::new(VecModel::from(vec![1]))
    });
    page.on_opens(|| OPENED.set(OPENED.get() + 1));
    let weak = page.as_weak();
    page.global::<TouchFeedback>().on_since_press(move || {
        let page = weak.unwrap();
        let since = WindowInner::from_pub(page.window()).time_since_press();
        since.as_millis() as i64
    });
    page.show().unwrap();
    wait(1000);

    for scrolls in [false, true] {
        for (number, control) in ["select", "menu button", "button", "icon button"]
            .into_iter()
            .enumerate()
        {
            let what = format!("{control}, scrolls {scrolls}");
            let y = 15. + 50. * number as f32 + if scrolls { 0. } else { 200. };
            page.finger(Started, y);
            wait(30);
            page.finger(Ended, y);
            assert_eq!(page.opened(), 1, "a tap on a {what}");

            page.finger(Started, y);
            wait(150);
            let on_press = i32::from(!scrolls);
            assert_eq!(OPENED.get(), on_press, "a finger rests on a {what}");
            page.finger(Ended, y);
            assert_eq!(page.opened(), 1, "it lifts from a {what}");

            page.finger(Started, y);
            wait(150);
            for step in 1..=6 {
                page.finger(Moved, y - 10. * step as f32);
                wait(20);
            }
            // The page would glide on otherwise, and the next tap only stop it.
            wait(100);
            page.finger(Ended, y - 60.);
            assert_eq!(page.opened(), on_press, "it moves on from a {what}");
            assert_eq!(page.get_scrolled() > 0., scrolls, "from a {what}");
            wait(3000);
            page.invoke_back_to_the_top();

            let (position, button) = (
                slint::LogicalPosition::new(15., y),
                PointerEventButton::Left,
            );
            let window = page.window();
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            assert_eq!(OPENED.get(), 1, "a mouse presses a {what}");
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            assert_eq!(page.opened(), 1, "a mouse clicks a {what}");
        }
    }
}
