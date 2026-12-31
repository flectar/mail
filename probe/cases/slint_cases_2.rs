// Generated from Slint 1.19.1's tests/cases. A probe, not for committing.
#![allow(warnings)]
mod slint_testing {
    pub use i_slint_core::input::{BackendMouseEvent, TouchPhase};
    pub use i_slint_core::items::AutoBool;
    pub use i_slint_core::lengths::LogicalPoint;
    pub use i_slint_core::platform::InternalEvent;
    pub use i_slint_core::window::{PopupWindowLocation, WindowInner};
    pub use i_slint_core::MotionPreference;
    use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent, software_renderer::{MinimalSoftwareWindow, RepaintBufferType}};
    use slint::{ComponentHandle, LogicalPosition, SharedString};
    use std::{cell::RefCell, rc::Rc};
    thread_local! { static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = RefCell::default(); }
    struct Backend;
    impl Platform for Backend {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            window.set_size(slint::PhysicalSize::new(800, 600));
            WINDOWS.with(|w| w.borrow_mut().push(window.clone()));
            Ok(window)
        }
        fn duration_since_start(&self) -> core::time::Duration { i_slint_core::animations::current_tick().into() }
    }
    pub fn init() { slint::platform::set_platform(Box::new(Backend)).unwrap(); }
    fn settle() {
        for window in WINDOWS.with(|w| w.borrow().clone()) {
            let size = window.size();
            let mut pixels = vec![slint::Rgb8Pixel::default(); (size.width * size.height) as usize];
            window.draw_if_needed(|r| { r.render(&mut pixels, size.width as usize); });
        }
    }
    pub fn mock_elapsed_time(ms: u64) {
        let tick = i_slint_core::animations::CURRENT_ANIMATION_DRIVER.with(|driver| {
            let mut tick = driver.current_tick();
            tick += core::time::Duration::from_millis(ms);
            driver.update_animations(tick);
            tick
        });
        i_slint_core::timers::TimerList::maybe_activate_timers(tick);
        i_slint_core::properties::ChangeTracker::run_change_handlers();
        settle();
    }
    pub fn send_mouse_click<C: ComponentHandle>(c: &C, x: f32, y: f32) {
        settle();
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        c.window().dispatch_event(WindowEvent::PointerMoved { position });
        c.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        mock_elapsed_time(50);
        c.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    }
    pub fn send_keyboard_char<C: ComponentHandle>(c: &C, ch: char, pressed: bool) {
        let text = SharedString::from(ch);
        c.window().dispatch_event(if pressed { WindowEvent::KeyPressed { text } } else { WindowEvent::KeyReleased { text } });
    }
    pub fn send_keyboard_string_sequence<C: ComponentHandle>(c: &C, s: &str) {
        for ch in s.chars() { send_keyboard_char(c, ch, true); send_keyboard_char(c, ch, false); }
    }
}
// tests/cases/callbacks/callback_change_reevaluation_repeated.slint
mod callbacks_callback_change_reevaluation_repeated {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test that setting a callback handler from native code triggers re-evaluation
// of property bindings that invoke that callback from *inside a repeater*.
// Regression test for https://github.com/slint-ui/slint/issues/12642

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;

    // A root callback invoked from a binding inside the repeater below.
    pure callback cell-width(int) -> length;

    in-out property <int> clicked-index: -1;

    for idx in 3: TouchArea {
        x: idx * 30phx;
        y: 0;
        width: root.cell-width(idx);
        height: 100phx;
        clicked => {
            root.clicked-index = idx;
        }
    }

    out property <bool> test: clicked-index == -1;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// No handler installed: cell-width returns 0, so no TouchArea is hittable.
slint_testing::send_mouse_click(&instance, 45., 50.);
assert_eq!(instance.get_clicked_index(), -1);

// Install a handler: the width bindings inside the repeater must re-evaluate.
instance.on_cell_width(|_| 30.);
slint_testing::send_mouse_click(&instance, 45., 50.);
assert_eq!(instance.get_clicked_index(), 1);
slint_testing::send_mouse_click(&instance, 15., 50.);
assert_eq!(instance.get_clicked_index(), 0);
slint_testing::send_mouse_click(&instance, 75., 50.);
assert_eq!(instance.get_clicked_index(), 2);

// Change the handler: the bindings must re-evaluate again, back to width 0.
instance.on_cell_width(|_| 0.);
instance.set_clicked_index(-1);
slint_testing::send_mouse_click(&instance, 45., 50.);
assert_eq!(instance.get_clicked_index(), -1);

Ok(())
}
}
// tests/cases/elements/element_ref_on_root_compo.slint
mod elements_element_ref_on_root_compo {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Allow for accessing built-in functions on root elements even with an injected window item

export component TestCase inherits TextInput {
    width: 100phx;
    height: 100phx;

    out property<bool> selection-set;

    text: "Hello World";
    if (true): TouchArea {
        clicked => {
            root.select-all();
            root.selection-set = root.anchor-position-byte-offset == 0 && root.cursor-position-byte-offset == 11;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(!instance.get_selection_set());
slint_testing::send_mouse_click(&instance, 5., 5.);
assert!(instance.get_selection_set());

Ok(())
}
}
// tests/cases/elements/flickable.slint
mod elements_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {


    width: 500phx;
    height: 500phx;
    no-frame: false;

    f := Flickable {
        x: 10phx;
        y: 10phx;
        width: parent.width - 20phx;
        height: parent.height - 20phx;
        content_width: 2100phx;
        content_height: 2100phx;

        flicked => {
            root.flicked += self.content_x/1phx * 100000 + self.content_y/1phx;
        }

        inner_ta := TouchArea {
            x: 150phx;
            y: 150phx;
            width: 50phx;
            height: 50phx;
            Rectangle {
                background: parent.pressed ? blue : parent.has_hover ? green : red;
            }
            clicked => {
                root.clicked = self.mouse_x/1phx * 100000 + self.mouse_y/1phx;
            }
            double-clicked => {
                root.double-clicked = self.mouse_x/1phx * 100000 + self.mouse_y/1phx;
            }
            pointer-event(event) => {
                if event.kind == PointerEventKind.cancel { root.inner_ta_events += "C"; }
                else if event.kind == PointerEventKind.down { root.inner_ta_events += "D"; }
                else if event.kind == PointerEventKind.up { root.inner_ta_events += "U"; }
            }
        }

        inner_f := Flickable {
            x: 250phx;
            y: 250phx;
            width: 100phx;
            height: 100phx;
            content_width: 400phx;
            content_height: 400phx;

            ta2 := TouchArea {
                x: 10phx;
                y: 10phx;
                width: 60phx;
                height: 60phx;
                Rectangle {
                    background: parent.pressed ? blue : parent.has_hover ? green : red;
                }
            }
        }

    }

    in-out property<length> offset_x: -f.content_x;
    in-out property<length> offset_y: -f.content_y;
    in-out property<bool> inner_ta_pressed: inner_ta.pressed;
    in-out property<bool> inner_ta_has_hover: inner_ta.has_hover;
    in-out property<string> inner_ta_events;
    in-out property<bool> ta2_has_hover: ta2.has_hover;
    in-out property<length> inner_offset_x: -inner_f.content_x;
    in-out property<length> inner_offset_y: -inner_f.content_y;
    in-out property<int> clicked;
    in-out property<int> double-clicked;
    in-out property <int> flicked;
}


}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test 1b
// Same idea as Test 1's pan, but the pan threshold is crossed by a *gradual* drag
// (a small move under the 8px threshold, then a bigger one) instead of a single big jump,
// and entirely within the 100ms DelayForwarding window (no mock_elapsed_time before the pan
// is detected). A gradual real-world drag routinely produces small moves before crossing the
// threshold, unlike a single scripted jump. https://github.com/slint-ui/slint/issues/5262
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(175.0, 175.0) });
assert!(instance.get_inner_ta_has_hover());

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(175.0, 175.0), button: PointerEventButton::Left });
assert!(instance.get_inner_ta_has_hover());

// Small move, still under the 8px pan threshold: forwarded to inner_ta (hover tracking runs),
// while the press itself is still held back by the Flickable's DelayForwarding.
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(178.0, 176.0) });
assert!(instance.get_inner_ta_has_hover());

// Now cross the pan threshold, all still within the 100ms delay: the Flickable intercepts
// and pans directly, without ever forwarding this event to inner_ta.
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 120.0) });
assert!(!instance.get_inner_ta_pressed());
assert!(!instance.get_inner_ta_has_hover(), "inner_ta should no longer be hovered once the Flickable took over the pan");

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test 1c
// Bounding case for Test 1b: same gradual drag, but the 100ms delay is allowed to resolve
// (delivering a real Pressed to inner_ta) *before* the drag crosses the pan threshold, matching
// Test 1's ordering. The press is no longer pending when the Flickable claims the pan,
// so the ordinary exit-event path in `send_exit_events` applies.
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(175.0, 175.0) });
assert!(instance.get_inner_ta_has_hover());

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(175.0, 175.0), button: PointerEventButton::Left });
assert!(instance.get_inner_ta_has_hover());

slint_testing::mock_elapsed_time(150);
assert!(instance.get_inner_ta_pressed()); // the delayed press has resolved for real
assert!(instance.get_inner_ta_has_hover());

// Small move, still under the 8px pan threshold.
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(178.0, 176.0) });
assert!(instance.get_inner_ta_has_hover());

// Cross the pan threshold: the Flickable intercepts and pans.
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 120.0) });
assert!(!instance.get_inner_ta_pressed());
assert!(!instance.get_inner_ta_has_hover());

Ok(())
}
#[test] fn t4() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test 1d
// A sub-threshold move during the delayed press enters inner_ta for the first time.
// Crossing the pan threshold then takes inner_ta out of the dispatch path.
// #5262
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(156.0, 180.0) });
assert!(!instance.get_inner_ta_has_hover());

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(156.0, 180.0), button: PointerEventButton::Left });
assert!(!instance.get_inner_ta_has_hover());

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(162.0, 181.0) });
assert!(instance.get_inner_ta_has_hover());

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 120.0) });
assert!(!instance.get_inner_ta_has_hover());
assert!(!instance.get_inner_ta_pressed());
assert_eq!(instance.get_inner_ta_events(), "");

Ok(())
}
#[test] fn t5() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test 1e
// A nested Flickable also leaves the dispatch path when the outer one claims the pan.
// The nested Flickable never received the press, so it holds no capture and must not scroll.
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(266.0, 300.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(266.0, 300.0), button: PointerEventButton::Left });
assert!(!instance.get_ta2_has_hover());

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(272.0, 301.0) });
assert!(instance.get_ta2_has_hover());

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200.0, 220.0) });
assert!(!instance.get_ta2_has_hover());
assert_eq!(instance.get_inner_offset_x(), 0.);
assert_eq!(instance.get_inner_offset_y(), 0.);
assert!(instance.get_offset_x() > 0.);

instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(200.0, 220.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(3000);
assert_eq!(instance.get_inner_offset_x(), 0.);
assert_eq!(instance.get_inner_offset_y(), 0.);

Ok(())
}
#[test] fn t6() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test 1f
// The Flickable takes the grab from a pressed inner_ta and cancels it.
// inner_ta reports one Cancel for the whole pan, not one per event.
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(180.0, 180.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(180.0, 180.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
assert!(instance.get_inner_ta_pressed());
assert_eq!(instance.get_inner_ta_events(), "D");

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(120.0, 130.0) });
assert!(!instance.get_inner_ta_pressed());
assert!(!instance.get_inner_ta_has_hover());
assert_eq!(instance.get_inner_ta_events(), "DC");

instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(120.0, 130.0), button: PointerEventButton::Left });
assert_eq!(instance.get_inner_ta_events(), "DC");
assert!(!instance.get_inner_ta_pressed());

Ok(())
}
}
// tests/cases/elements/flickable_click_passthrough.slint
mod elements_flickable_click_passthrough {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A Flickable that cannot pan in either direction (its content fits within its own size) must not swallow
// a press/release that no descendant claims: it should be forwarded to whatever is underneath,
// the same way it already happens for wheel events.
// See issues #8973 and #13118.

export component TestCase inherits Window {
    width: 400px;
    height: 200px;

    // Left half: non-scrollable Flickable on top of a TouchArea. The click must pass through.
    TouchArea {
        x: 0px;
        width: 200px;
        height: 200px;
        clicked => { root.non-scrollable-clicked = true; }
    }
    Flickable {
        x: 0px;
        width: 200px;
        height: 200px;
        content-width: self.width;
        content-height: self.height;
    }

    TouchArea {
        x: 200px;
        width: 200px;
        height: 200px;
        clicked => { root.scrollable-clicked-count += 1; }
    }
    scrollable-flick := Flickable {
        x: 200px;
        width: 200px;
        height: 200px;
        content-width: self.width;
        content-height: 400px;
    }

    out property <bool> non-scrollable-clicked: false;
    out property <int> scrollable-clicked-count: 0;
    out property <length> scrollable-content-y: scrollable-flick.content-y;
}

// Reproduction from issue #8973: a non-scrollable Flickable nested inside a TouchArea,
// with only non-interactive content inside the Flickable.
// Clicking the Flickable's content must still reach the enclosing TouchArea,
// since the Flickable can't pan in either direction.
export component TestCaseWrapped inherits Window {
    width: 100px;
    height: 100px;

    TouchArea {
        clicked => { root.counter += 1; }

        Flickable {
            width: 50px;
            height: 50px;
            content-width: self.width;
            content-height: self.height;

            Rectangle {
                background: gray;
            }
        }
    }

    out property <int> counter: 0;
}

export component TestCaseWrappedPannable inherits Window {
    width: 100px;
    height: 100px;

    TouchArea {
        clicked => { root.counter += 1; }

        flick := Flickable {
            width: 50px;
            height: 50px;
            content-width: 60px;
            content-height: 60px;

            Rectangle {
                width: 60px;
                height: 60px;
                background: gray;
            }
        }
    }

    out property <int> counter: 0;
    out property <length> content-y: flick.content-y;
}

export component TestCaseWrappedMoved inherits Window {
    width: 100px;
    height: 100px;

    ta := TouchArea {
        clicked => { root.counter += 1; }

        Flickable {
            width: 100px;
            height: 100px;
            content-width: 100px;
            content-height: 200px;
        }
    }

    out property <int> counter: 0;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

// Click into the non-scrollable Flickable: it can't pan, so the click reaches the TouchArea underneath.
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
assert_eq!(instance.get_non_scrollable_clicked(), true);
assert_eq!(instance.get_scrollable_clicked_count(), 0);

// A pannable Flickable passes a quick click only to its ancestors, not to a sibling underneath.
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(300.0, 100.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(300.0, 100.0), button: PointerEventButton::Left });
assert_eq!(instance.get_scrollable_clicked_count(), 0);
assert_eq!(instance.get_scrollable_content_y(), 0.);

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(300.0, 100.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 50.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 10.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(300.0, 10.0), button: PointerEventButton::Left });
assert_eq!(instance.get_scrollable_content_y(), -90.);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseWrapped::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseWrappedPannable::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);
assert_eq!(instance.get_content_y(), 0.);

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(25.0, 15.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(25.0, 5.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 5.0), button: PointerEventButton::Left });
assert_eq!(instance.get_content_y(), -10.);
assert_eq!(instance.get_counter(), 1);

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseWrappedMoved::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(60.0, 50.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(60.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1, "The flickable didn't take it so the TouchArea can");

Ok(())
}
#[test] fn t4() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseWrappedMoved::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(60.0, 50.0) });
slint_testing::mock_elapsed_time(150);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(60.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
assert_eq!(instance.get_counter(), 1, "The flickable didn't take it so the TouchArea can");

Ok(())
}
#[test] fn t5() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseWrappedMoved::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(60.0, 50.0) });
slint_testing::mock_elapsed_time(150);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(60.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
assert_eq!(instance.get_counter(), 1, "The flickable didn't take it so the TouchArea can");

Ok(())
}
#[test] fn t6() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseWrappedMoved::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

Ok(())
}
}
// tests/cases/elements/flickable_delayed_exit.slint
mod elements_flickable_delayed_exit {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 300px;
    height: 200px;

    out property <bool> first-hover <=> first.has-hover;
    out property <bool> first-pressed <=> first.pressed;
    out property <bool> second-hover <=> second.has-hover;
    in-out property <int> tooltip-created;
    in-out property <int> first-clicked;
    in-out property <int> first-double-clicked;

    Flickable {
        width: parent.width;
        height: parent.height;
        content-width: 600px;
        content-height: 400px;

        first := TouchArea {
            clicked => { root.first-clicked += 1; }
            double-clicked => { root.first-double-clicked += 1; }
            x: 100px;
            y: 50px;
            width: 50px;
            height: 50px;
        }
        second := TouchArea {
            x: 150px;
            y: 50px;
            width: 50px;
            height: 50px;
        }
        TouchArea {
            x: 200px;
            y: 100px;
            width: 50px;
            height: 50px;
        }
        Rectangle {
            x: 200px;
            y: 100px;
            width: 50px;
            height: 50px;
            Tooltip {
                Rectangle {
                    width: 40px;
                    height: 20px;
                    init => { root.tooltip-created += 1; }
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Resolving the delayed press must clear hover on an abandoned sibling.
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(148.0, 75.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(148.0, 75.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(152.0, 75.0) });
assert!(instance.get_second_hover());
assert!(!instance.get_first_pressed());
slint_testing::mock_elapsed_time(150);
assert!(instance.get_first_pressed());
assert!(instance.get_first_hover());
assert!(!instance.get_second_hover(), "the first TouchArea now owns the grab");

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// A tooltip entered during the delay must not appear after the Flickable claims the pan.
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(196.0, 125.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(196.0, 125.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(202.0, 125.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 125.0) });
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_tooltip_created(), 0, "the pan must cancel the tooltip timer");

Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// An observer reached again by the delayed press must keep its tooltip timer.
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(202.0, 125.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(204.0, 125.0) });
slint_testing::mock_elapsed_time(150);
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_tooltip_created(), 1);

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// A speculative sibling visit must not replace the delayed click target.
use slint::{platform::{WindowEvent, PointerEventButton}, LogicalPosition};
let instance = TestCase::new().unwrap();
for _ in 0..2 {
    instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(148.0, 75.0) });
    instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(148.0, 75.0), button: PointerEventButton::Left });
    instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(152.0, 75.0) });
    slint_testing::mock_elapsed_time(150);
    instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(148.0, 75.0), button: PointerEventButton::Left });
}
assert_eq!(instance.get_first_clicked(), 2);
assert_eq!(instance.get_first_double_clicked(), 1);

Ok(())
}
}
// tests/cases/elements/flickable_focus.slint
mod elements_flickable_focus {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    preferred-width: 500px;
    preferred-height: 500px;
    no-frame: false;

    f := Flickable {
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        content_width: 2100px;
        content_height: 2100px;

        VerticalLayout {
            padding: 0;
            Rectangle {
                width: 100%;
                height: 20px;
            }

            HorizontalLayout {
                Rectangle {
                    width: 20px;
                    height: 100%;
                }

                inner_ta := TouchArea {
                    width: 50px;
                    height: 50px;
                    fs := FocusScope {
                        Rectangle { }
                    }
                }
            }
        }
    }

    public function set-focus() {
        fs.focus();
    }
    public function remove-focus() {
        fs.clear-focus();
    }

    in-out property <length> offset_x: -f.content_x;
    in-out property <length> offset_y: -f.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test that focused items stay visible when resizing the window

use slint::{LogicalSize, LogicalPosition, platform::WindowEvent};
let instance = TestCase::new().unwrap();
instance.window().dispatch_event(WindowEvent::Resized { size: LogicalSize::new(70., 70.) });
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 0.);
instance.window().dispatch_event(WindowEvent::Resized { size: LogicalSize::new(500., 500.) });
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 0.);
instance.invoke_set_focus();
instance.window().dispatch_event(WindowEvent::Resized { size: LogicalSize::new(70., 70.) });
assert_eq!(instance.get_offset_x(), 20.);
assert_eq!(instance.get_offset_y(), 20.);

// Test that items that gain focus scroll smoothly to visible

instance.invoke_remove_focus();
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(25.0, 25.0), delta_x: 20.0, delta_y: 20.0 });
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 0.);
instance.invoke_set_focus();
assert_eq!(instance.get_offset_x(), 0.);
assert_eq!(instance.get_offset_y(), 0.);
slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), 20.);
assert_eq!(instance.get_offset_y(), 20.);


Ok(())
}
}
// tests/cases/elements/flickable_text_double_click.slint
mod elements_flickable_text_double_click {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test TextInput inside a Flickable: double-click selects a word
// and the mouse cursor stays as "text" during the Flickable press delay

export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;

    flick := Flickable {
        x: 0phx;
        y: 0phx;
        width: 500phx;
        height: 500phx;
        content-height: 2000phx;

        ti := TextInput {
            x: 0phx;
            y: 0phx;
            width: 200phx;
            height: 30phx;
            font-family: "FixedTestFont";
            font-size: 10phx;
        }
    }

    out property <string> test_text <=> ti.text;
    out property <int> test_cursor_pos: ti.cursor-position-byte-offset;
    out property <int> test_anchor_pos: ti.anchor-position-byte-offset;
    out property <bool> has_selection: test_cursor_pos != test_anchor_pos;
    out property <bool> input_focused: ti.has-focus;
}


}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::*;
use i_slint_core::platform::WindowEventDispatchResult::*;

let instance = TestCase::new().unwrap();
let window = instance.window();

// No element has focus yet, all key events ignored
let res = window.dispatch_event_with_result(platform::WindowEvent::KeyPressed { text: 'a'.into() });
assert_eq!(res.unwrap(), Rejected);
let res = window.dispatch_event_with_result(platform::WindowEvent::KeyPressRepeated { text: 'a'.into() });
assert_eq!(res.unwrap(), Rejected);
let res = window.dispatch_event_with_result(platform::WindowEvent::KeyReleased { text: 'a'.into() });
assert_eq!(res.unwrap(), Rejected);

// Click to focus the TextInput
slint_testing::send_mouse_click(&instance, 50.0, 15.0);
assert!(instance.get_input_focused());

// KeyPressed and KeyPressRepeated are accepted by the focused TextInput
let res = window.dispatch_event_with_result(platform::WindowEvent::KeyPressed { text: 'a'.into() });
assert_eq!(res.unwrap(), Accepted);
let res = window.dispatch_event_with_result(platform::WindowEvent::KeyPressRepeated { text: 'a'.into() });
assert_eq!(res.unwrap(), Accepted);

// KeyReleased is always ignored
let res = window.dispatch_event_with_result(platform::WindowEvent::KeyReleased { text: 'a'.into() });
assert_eq!(res.unwrap(), Rejected);

Ok(())
}
}
// tests/cases/elements/listview-ensure-visible-row.slint
mod elements_listview_ensure_visible_row {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView, Button  } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 400px;
    height: 540px;

    out property <length> content-y <=> listview.content-y;
    out property <length> visible-height <=> listview.visible-height;
    out property listview-content-height <=> listview.content-height;

    callback ensure_visible_row(int, ScrollBehavior);
    ensure_visible_row(row, behavior) => {
        listview.ensure_row_visible(row, behavior)
    }

    VerticalLayout {
        Button {
            text: "Click to jump";
            clicked => {
                listview.ensure_row_visible(6, ScrollBehavior.instant);
            }
        }
        listview := ListView {
            for data in [
                { text: "Blue", color: #0000ff, bg: #eeeeee},
                { text: "Red", color: #ff0000, bg: #eeeeee},
                { text: "Green", color: #00ff00, bg: #eeeeee},
                { text: "Yellow", color: #ffff00, bg: #222222 },
                { text: "Black", color: #000000, bg: #eeeeee },
                { text: "White", color: #ffffff, bg: #222222 },
                { text: "Magenta", color: #ff00ff, bg: #eeeeee },
                { text: "Cyan", color: #00ffff, bg: #222222 },
            ] : delegate := Rectangle {
                height: 200px;
                background: @linear-gradient(90deg, data.bg,data.bg.brighter(0.5));
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::{platform::WindowEvent, LogicalPosition};

const BLUE_RECTANGLE_INDEX: i32 = 0;
const RED_RECTANGLE_INDEX: i32 = 1;
const BLACK_RECTANGLE_INDEX: i32 = 4;
const CYAN_RECTANGLE_INDEX: i32 = 7;
const RECTANGLE_HEIGHT: f32 = 200.;

let instance = TestCase::new().unwrap();
let ensure_visible_and_layout = |row| {
    instance.invoke_ensure_visible_row(row, ScrollBehavior::Instant);
    slint_testing::mock_elapsed_time(16);
    instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1., 1.) });
    instance.get_content_y()
};
let bottom_aligned = |row: i32| -((row + 1) as f32 * RECTANGLE_HEIGHT - instance.get_visible_height());

assert_eq!(instance.get_listview_content_height(), 8. * RECTANGLE_HEIGHT);
assert_eq!(instance.get_content_y(), 0.);

// A row below the viewport ends up at the bottom edge.
assert_eq!(ensure_visible_and_layout(BLACK_RECTANGLE_INDEX), bottom_aligned(BLACK_RECTANGLE_INDEX));
assert_eq!(ensure_visible_and_layout(CYAN_RECTANGLE_INDEX), bottom_aligned(CYAN_RECTANGLE_INDEX));

// A row above the viewport ends up at the top edge.
assert_eq!(ensure_visible_and_layout(RED_RECTANGLE_INDEX), -RECTANGLE_HEIGHT);

// A fully visible row doesn't move.
assert_eq!(ensure_visible_and_layout(RED_RECTANGLE_INDEX), -RECTANGLE_HEIGHT);

assert_eq!(ensure_visible_and_layout(BLUE_RECTANGLE_INDEX), 0.);

Ok(())
}
}
// tests/cases/elements/listview_click_open.slint
mod elements_listview_click_open {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";

component Item inherits Text {
    in-out property <int> index;
    text: "I'm item #" + index;
    Rectangle {
        border-width: 1px;
        border-color: red;
    }
}

export component TestCase inherits Window {
    width:  300phx;
    height: 300phx;

    in-out property <int> last_clicked: -1;

    in-out property <length> item-height: 25phx;
    in-out property <length> listview-y <=> lv.content_y;

    lv := ListView {
        for i in 200: r := Item {
            index: i;
            height: item-height;
            property <bool> open;
            HorizontalLayout {
                TouchArea {
                    clicked => {
                        if (open) {
                            r.height = item-height;
                            open = false;
                        } else {
                            lv.content_y = -r.y;
                            r.height = lv.visible-height;
                            open = true;
                        }
                    }
                }
                TouchArea {
                    clicked => {
                        root.last-clicked = i;
                    }
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// Open the item 6
slint_testing::send_mouse_click(&instance, 50., 25. * 6. + 10.);
slint_testing::send_mouse_click(&instance, 250., 10.);
assert_eq!(instance.get_last_clicked(), 6);
instance.set_last_clicked(-1);
slint_testing::send_mouse_click(&instance, 250., 270.);
assert_eq!(instance.get_last_clicked(), 6);

// Close the item 6
slint_testing::send_mouse_click(&instance, 50., 160.);
// Item 6 should stay the first, so in position 3 we have the 9th item
slint_testing::send_mouse_click(&instance, 250., 25. * 3. + 10.);
assert_eq!(instance.get_last_clicked(), 9);

// Open the 10th item (position 4)
slint_testing::send_mouse_click(&instance, 50., 25. * 4. + 10.);
slint_testing::send_mouse_click(&instance, 250., 10.);
assert_eq!(instance.get_last_clicked(), 10);
instance.set_last_clicked(-1);
slint_testing::send_mouse_click(&instance, 250., 270.);
assert_eq!(instance.get_last_clicked(), 10);

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_exported_window.slint
mod elements_listview_ensure_row_visible_exported_window {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// `UsedWindow` is both an exported root and a sub-component of `TestCase`, so the compiler visits it twice.
// The second visit used to report "Remove the body of 'ensure-row-visible'" for the std-widgets ListView.
// Exports are visited in name order, and the error only showed when `UsedWindow` sorted after `TestCase`.

import { ListView } from "std-widgets.slint";

export component UsedWindow inherits Window {
    width: 300px;
    height: 300px;

    out property <length> content-y <=> listview.content-y;

    public function scroll-to-row(row: int) {
        listview.ensure-row-visible(row, ScrollBehavior.instant);
    }

    listview := ListView {
        width: 300px;
        height: 300px;
        for i in 20: Rectangle {
            height: 100px;
        }
    }
}

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    out property <length> content-y <=> inner.content-y;

    callback scroll-to-row(int);
    scroll-to-row(row) => {
        inner.scroll-to-row(row);
    }

    inner := UsedWindow { }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
instance.invoke_scroll_to_row(5);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1., 1.) });
// Row 5 ends at 600px, so it ends up at the bottom edge of the 300px viewport.
assert_eq!(instance.get_content_y(), -300.);

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_smooth.slint
mod elements_listview_ensure_row_visible_smooth {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 600px;
    height: 640px;

    callback ensure-row-visible(int, ScrollBehavior);
    ensure-row-visible(row, behavior) => {
        listview.ensure-row-visible(row, behavior);
    }

    out property <length> content-y <=> listview.content-y;
    out property <length> visible-height <=> listview.visible-height;
    in-out property <int> clicked-index: -1;

    listview := ListView {
        x: 0;
        y: 0;
        width: 600px;
        height: 600px;

        for i in 1000000: Rectangle {
            height: 50px;
            background: i.mod(2) == 0 ? blue : red;

            TouchArea {
                clicked => {
                    root.clicked-index = i;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::{platform::PointerEventButton, platform::WindowEvent, LogicalPosition};
use slint_testing::{BackendMouseEvent, LogicalPoint, TouchPhase};

const ROW_HEIGHT: f32 = 50.;
const FRAME_MS: u64 = 16;
const MAX_SCROLL_DURATION_MS: u64 = 3000;
const MAX_JUMP_LANDING_DISTANCE_IN_VIEWPORTS: f32 = 10.;
const EPSILON: f32 = 0.01;
const PROBE_INSET: f32 = 2.;
const OUTSIDE_LISTVIEW: LogicalPosition = LogicalPosition::new(300., 620.);

let instance = TestCase::new().unwrap();
let window = instance.window();
let viewport = instance.get_visible_height();
let jump_min_step = 2. * viewport;

let top_aligned = |row: i32| -(row as f32 * ROW_HEIGHT);
let bottom_aligned = |row: i32| -((row + 1) as f32 * ROW_HEIGHT - viewport);
let expected_content_y = |row: i32, content_y: f32| {
    let row_top = row as f32 * ROW_HEIGHT;
    if row_top < -content_y {
        top_aligned(row)
    } else if row_top + ROW_HEIGHT > -content_y + viewport {
        bottom_aligned(row)
    } else {
        content_y
    }
};

let advance_frame_and_layout = || {
    slint_testing::mock_elapsed_time(FRAME_MS);
    window.dispatch_event(WindowEvent::PointerMoved { position: OUTSIDE_LISTVIEW });
    instance.get_content_y()
};

let run_until_settled = || {
    let mut positions = vec![instance.get_content_y()];
    let mut unchanged_frames = 0;
    while unchanged_frames < 3 {
        assert!(
            positions.len() as u64 * FRAME_MS <= MAX_SCROLL_DURATION_MS,
            "scrolling didn't settle within {MAX_SCROLL_DURATION_MS} ms: {positions:?}"
        );
        let y = advance_frame_and_layout();
        // Far down the list, an f32 `content-y` only has a resolution of a few pixels,
        // so a scroll from rest takes a few frames until it moves.
        let started = y != positions[0];
        unchanged_frames = if started && y == *positions.last().unwrap() { unchanged_frames + 1 } else { 0 };
        positions.push(y);
    }
    positions
};

let steps = |positions: &[f32]| positions.windows(2).map(|w| w[1] - w[0]).collect::<Vec<_>>();

let assert_settled_at = |positions: &[f32], expected: f32| {
    let last = *positions.last().unwrap();
    assert!((last - expected).abs() < 0.5, "expected content-y {expected}, got {last}: {positions:?}");
};

let assert_monotonic = |steps: &[f32], direction: f32| {
    assert!(
        steps.iter().all(|s| s * direction >= -EPSILON),
        "content-y must only move toward the target: {steps:?}"
    );
};

let assert_stays_at = |content_y: f32| {
    for _ in 0..(MAX_SCROLL_DURATION_MS / FRAME_MS) {
        assert_eq!(advance_frame_and_layout(), content_y);
    }
};

let scroll_instantly_to = |row: i32| {
    instance.invoke_ensure_row_visible(row, ScrollBehavior::Instant);
    advance_frame_and_layout();
};

let row_at = |y: f32| {
    instance.set_clicked_index(-1);
    let position = LogicalPosition::new(300., y);
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    instance.get_clicked_index()
};

let assert_shows_rows = |first: i32, last: i32| {
    assert_eq!(row_at(PROBE_INSET), first, "row {first} must be at the viewport's top edge");
    assert_eq!(row_at(viewport - PROBE_INSET), last, "row {last} must be at the viewport's bottom edge");
};

// Accelerates, jumps once to a few viewports before the target, then decelerates onto it.
let assert_far_scroll = |row: i32| {
    let start = instance.get_content_y();
    let expected = expected_content_y(row, start);
    let direction = (expected - start).signum();

    instance.invoke_ensure_row_visible(row, ScrollBehavior::Smooth);
    let positions = run_until_settled();
    assert_settled_at(&positions, expected);

    let steps = steps(&positions);
    assert_monotonic(&steps, direction);

    let jumps = steps.iter().enumerate().filter(|(_, s)| s.abs() > jump_min_step).map(|(i, _)| i).collect::<Vec<_>>();
    assert_eq!(jumps.len(), 1, "expected exactly one jump to row {row}: {steps:?}");
    let jump = jumps[0];

    let accelerating = steps[..jump].iter().copied().filter(|s| *s != 0.).collect::<Vec<_>>();
    assert!(accelerating.len() >= 2, "expected the scroll to build up speed before jumping: {steps:?}");
    assert!(
        accelerating.windows(2).all(|w| w[1].abs() >= w[0].abs() - EPSILON),
        "speed must not drop before the jump: {accelerating:?}"
    );
    assert!(
        accelerating.last().unwrap().abs() > accelerating[0].abs(),
        "expected the speed to increase before the jump: {accelerating:?}"
    );

    let landing_distance = (positions[jump + 1] - expected).abs();
    assert!(
        landing_distance >= viewport && landing_distance <= MAX_JUMP_LANDING_DISTANCE_IN_VIEWPORTS * viewport,
        "the jump must land a few viewports before the target, landed {landing_distance} away: {positions:?}"
    );

    let decelerating = steps[jump + 1..].iter().copied().filter(|s| *s != 0.).collect::<Vec<_>>();
    assert!(!decelerating.is_empty(), "expected an animation after the jump: {steps:?}");
    assert!(
        decelerating.windows(2).all(|w| w[1].abs() <= w[0].abs() + EPSILON),
        "speed must only decrease after the jump: {decelerating:?}"
    );
};

assert_eq!(instance.get_content_y(), 0.);

// Far below the viewport.
assert_far_scroll(900);

// Far above the viewport.
scroll_instantly_to(999999);
assert_eq!(instance.get_content_y(), bottom_aligned(999999));
assert_far_scroll(5);

// Close to the viewport: no jump.
scroll_instantly_to(0);
assert_eq!(instance.get_content_y(), 0.);
instance.invoke_ensure_row_visible(20, ScrollBehavior::Smooth);
let positions = run_until_settled();
assert_settled_at(&positions, bottom_aligned(20));
let near_steps = steps(&positions);
assert_monotonic(&near_steps, -1.);
assert!(near_steps.iter().all(|s| s.abs() <= jump_min_step), "a close row must not jump: {near_steps:?}");

// Already fully visible.
scroll_instantly_to(0);
instance.invoke_ensure_row_visible(3, ScrollBehavior::Smooth);
assert_stays_at(0.);
assert_shows_rows(0, 11);

// Out of range.
instance.invoke_ensure_row_visible(1000000, ScrollBehavior::Smooth);
assert_stays_at(0.);
assert_shows_rows(0, 11);
instance.invoke_ensure_row_visible(-1, ScrollBehavior::Smooth);
assert_stays_at(0.);
assert_shows_rows(0, 11);

// An instant request stops a running smooth scroll.
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
for _ in 0..5 {
    advance_frame_and_layout();
}
scroll_instantly_to(0);
assert_eq!(instance.get_content_y(), 0.);
assert_stays_at(0.);

// A new smooth request replaces the running one.
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
for _ in 0..5 {
    advance_frame_and_layout();
}
let expected = expected_content_y(100, instance.get_content_y());
instance.invoke_ensure_row_visible(100, ScrollBehavior::Smooth);
assert_settled_at(&run_until_settled(), expected);

// Wheel scrolling stops a running smooth scroll.
scroll_instantly_to(0);
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
for _ in 0..5 {
    advance_frame_and_layout();
}
window.dispatch_event(WindowEvent::internal(BackendMouseEvent::Wheel {
    position: LogicalPoint::new(300., 300.),
    delta_x: 0.,
    delta_y: 100.,
    phase: TouchPhase::Moved,
}));
let positions = run_until_settled();
let wheel_steps = steps(&positions);
assert!(
    wheel_steps.iter().all(|s| s.abs() <= jump_min_step),
    "the interrupted scroll must not jump: {wheel_steps:?}"
);
let last = *positions.last().unwrap();
assert!(
    last > bottom_aligned(900) + MAX_JUMP_LANDING_DISTANCE_IN_VIEWPORTS * viewport,
    "the interrupted scroll must not reach row 900, stopped at {last}"
);
assert_stays_at(last);

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_smooth_touch.slint
mod elements_listview_ensure_row_visible_smooth_touch {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A touch stops a smooth `ensure-row-visible` for good.
// It used to restart under a held finger once a drag brought the row within braking distance.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 600px;
    height: 640px;

    callback ensure-row-visible(int, ScrollBehavior);
    ensure-row-visible(row, behavior) => {
        listview.ensure-row-visible(row, behavior);
    }

    out property <length> content-y <=> listview.content-y;

    listview := ListView {
        x: 0;
        y: 0;
        width: 600px;
        height: 600px;

        for i in 1000: Rectangle {
            height: 50px;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::{platform::WindowEvent, LogicalPosition};
use slint_testing::{InternalEvent, LogicalPoint, TouchPhase};

const FRAME_MS: u64 = 16;
const HOLD_FRAMES: usize = 60;
const OUTSIDE_LISTVIEW: LogicalPosition = LogicalPosition::new(300., 620.);

let instance = TestCase::new().unwrap();
let window = instance.window();

let advance_frame_and_layout = || {
    slint_testing::mock_elapsed_time(FRAME_MS);
    window.dispatch_event(WindowEvent::PointerMoved { position: OUTSIDE_LISTVIEW });
};

let touch = |y: f32, phase: TouchPhase| {
    window.dispatch_event(WindowEvent::internal(InternalEvent::Touch {
        id: 1,
        position: LogicalPoint::new(300., y),
        phase,
        event_time: None,
        history: Default::default(),
    }))
};

// Holds the finger still at `y` and checks that the content stays where the finger put it.
let assert_holds_still = |y: f32| {
    let held = instance.get_content_y();
    for _ in 0..HOLD_FRAMES {
        slint_testing::mock_elapsed_time(FRAME_MS);
        touch(y, TouchPhase::Moved);
        assert_eq!(instance.get_content_y(), held, "the content must not move under a held finger");
    }
};

let start_smooth_scroll = |row: i32| {
    instance.invoke_ensure_row_visible(0, ScrollBehavior::Instant);
    advance_frame_and_layout();
    instance.invoke_ensure_row_visible(row, ScrollBehavior::Smooth);
    for _ in 0..5 {
        advance_frame_and_layout();
    }
    assert!(instance.get_content_y() < 0., "the smooth scroll must have started");
};

// Touch down and hold.
start_smooth_scroll(900);
touch(300., TouchPhase::Started);
assert_holds_still(300.);
touch(300., TouchPhase::Ended);

// Drag towards row 30 until it's within braking distance, then hold.
// The row ends at -950, and the drag ends about 20px before.
start_smooth_scroll(30);
let mut y = 560.;
touch(y, TouchPhase::Started);
for _ in 0..46 {
    y -= 20.;
    slint_testing::mock_elapsed_time(FRAME_MS);
    touch(y, TouchPhase::Moved);
}
assert!(instance.get_content_y() > -950., "the drag must end before the row, at {}", instance.get_content_y());
assert_holds_still(y);
touch(y, TouchPhase::Ended);

Ok(())
}
}
// tests/cases/elements/timer_start_stop_restart.slint
mod elements_timer_start_stop_restart {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0
component Other inherits Rectangle {
    out property <string> res;
    callback stop_rect_timer();
    callback start_rect_timer();
    callback restart_rect_timer();

    timer := Timer {
        interval: 250ms;
        running: false;
        triggered => {
            res += "t";
        }
    }

    stop_rect_timer => {
        timer.stop();
    }
    start_rect_timer => {
        timer.start();
    }
    restart_rect_timer => {
        timer.restart();
    }
}

export component TestCase inherits Window {
    out property <string> result1;
    out property <string> result2;
    out property <string> result3;
    out property <string> result4;
    in-out property <bool> validRect;

    other := Other {}

    // multiple timers so we can ensure that the index resolution is working correctly
    timer1 := Timer {
        interval: 1s;
        running: false;
        triggered => {
            result1 += "1";
        }
    }

    timer2 := Timer {
        interval: 50ms;
        running: false;
        triggered => {
            result2 += "1";
        }
    }

    // checks if its working in another element
    Rectangle {
        timer3 := Timer {
            interval: 3s;
            running: false;
            triggered => {
                root.result3 += "1";
                self.stop();
            }
        }
        init => {
            timer3.start();
        }
    }

    // checks if it is working in a conditional
    if (validRect): TouchArea{
        width: 10px;
        height: 10px;
        timer4 := Timer {
            interval: 4s;
            running: false;
            triggered => {
                root.result4 += "1";
                self.stop();
            }
        }
        clicked => {
            // this is just here to load the actual area
        }
        init => {
            timer4.start();
        }
    }

    public function start_timer1() {
        timer1.start();
    }

    public function stop_timer1() {
        timer1.stop();
    }

    public function restart_timer1() {
        timer1.restart();
    }

    public function start_timer2() {
        timer2.start();
    }

    public function stop_timer2() {
        timer2.stop();
    }

    public function restart_timer2() {
        timer2.restart();
    }

    public function start_other_timer() {
        other.start_rect_timer();
    }

    public function stop_other_timer() {
        other.stop_rect_timer();
    }

    public function restart_other_timer() {
        other.restart_rect_timer();
    }
    public function get_other_res() -> string {
        return other.res;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(3000);
assert_eq!(instance.get_result3(), "1");
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_result3(), "1");
instance.invoke_start_timer1();
// any time we invoke one of these we need to double up on the mock time
// the first will just trigger the change handler processing, and the second the actual timer
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_result1(), "1");
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_result1(), "11");
instance.invoke_stop_timer1();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(1500);
assert_eq!(instance.get_result1(), "11");
instance.invoke_restart_timer1();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_result1(), "111");
instance.invoke_start_timer1();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(500);
assert_eq!(instance.get_result1(), "111");
instance.invoke_restart_timer1();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_result1(), "111");
slint_testing::mock_elapsed_time(400);
assert_eq!(instance.get_result1(), "1111");

instance.invoke_start_timer2();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.get_result2(), "1");
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.get_result2(), "11");
instance.invoke_stop_timer2();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_result2(), "11");
instance.invoke_restart_timer2();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.get_result2(), "111");
instance.invoke_start_timer2();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(25);
assert_eq!(instance.get_result2(), "111");
instance.invoke_restart_timer2();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(30);
assert_eq!(instance.get_result2(), "111");
slint_testing::mock_elapsed_time(20);
assert_eq!(instance.get_result2(), "1111");

instance.set_validRect(true);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result4(), "");
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(4000);
assert_eq!(instance.get_result4(), "1");
slint_testing::mock_elapsed_time(4000);
assert_eq!(instance.get_result4(), "1");

assert_eq!(instance.invoke_get_other_res(), "");
instance.invoke_start_other_timer();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(250);
assert_eq!(instance.invoke_get_other_res(), "t");
instance.invoke_stop_other_timer();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(300);
assert_eq!(instance.invoke_get_other_res(), "t");
instance.invoke_start_other_timer();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(250);
assert_eq!(instance.invoke_get_other_res(), "tt");
slint_testing::mock_elapsed_time(50);
instance.invoke_restart_other_timer();
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(200);
assert_eq!(instance.invoke_get_other_res(), "tt");
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.invoke_get_other_res(), "ttt");

Ok(())
}
}
// tests/cases/focus/focus_change_event_reason.slint
mod focus_focus_change_event_reason {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button, VerticalBox } from "std-widgets.slint";
export component TestCase inherits Rectangle {
    width: 400phx;
    height: 400phx;

    VerticalLayout {
        fs1 := FocusScope {
            focus-changed-event(reason) => {
                root.scope-focus-reason = reason;
            }
        }

        fs2 := FocusScope { }

        disabled := FocusScope {
            height: 0px;
            enabled: false;
        }

        hidden := FocusScope {
            height: 0px;
            visible: false;
        }
    }

    popup := PopupWindow { }

    public function show-popup() {
        popup.show();
    }

    public function focus-fs1() {
        fs1.focus();
    }

    public function focus-fs2() {
        fs2.focus();
    }

    public function focus-disabled() {
        disabled.focus();
    }

    out property <bool> scope-has-focus: fs1.has-focus;
    out property <FocusReason> scope-focus-reason;
    out property <bool> hidden-has-focus: hidden.has-focus;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::platform::WindowEvent;
use slint::private_unstable_api::re_exports::FocusReason;

let instance = TestCase::new().unwrap();

// gain focus from tabbing
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::TabNavigation);

// lose focus from tabbing
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(!instance.get_scope_has_focus());

// gain focus from clicking
slint_testing::send_mouse_click(&instance, 5., 5.);
assert!(instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::PointerClick);

// lose focus from clicking
slint_testing::send_mouse_click(&instance, 5., 300.);
assert!(!instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::PointerClick);

// tab to refocus for further testing
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(instance.get_scope_has_focus());

// lose focus from popup
instance.invoke_show_popup();
assert!(!instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::PopupActivation);

// gain focus from closing popup
slint_testing::send_mouse_click(&instance, 5., 5.);
assert!(instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::PopupActivation);

// lose focus from built-in function
instance.invoke_focus_fs2();
assert!(!instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::Programmatic);

// gain focus from built-in function
instance.invoke_focus_fs1();
assert!(instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::Programmatic);

// lose focus from alt-tabbing
instance.window().dispatch_event(WindowEvent::WindowActiveChanged(false));
assert!(!instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::WindowActivation);

// gain focus from alt-tabbing
instance.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
assert!(instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::WindowActivation);

// focus() on a disabled item moves on to the next visible one, as tabbing does (issue #14893)
instance.invoke_focus_fs2();
instance.invoke_focus_disabled();
assert!(!instance.get_hidden_has_focus());
assert!(instance.get_scope_has_focus());
assert_eq!(instance.get_scope_focus_reason(), FocusReason::TabNavigation);

Ok(())
}
}
// tests/cases/focus/keyboard_focus2.slint
mod focus_keyboard_focus2 {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore backtab

import { VerticalBox, ListView } from "std-widgets.slint";

export component TestCase inherits Window {
  width: 500px;
  height: 400px;

  in-out property <[string]> features : [ "f" ];
  in-out property <string> result;

  VerticalBox {
    VerticalBox {
      if true: ListView {
        for f in features: FocusScope {
          key-pressed(event) => {
              if (event.text == "X") {
                  result += "1:";
                  return accept;
              }
              return reject;
          }
        }
      }
      if false: Rectangle { }
    }
    FocusScope {
      key-pressed(event) => {
          if (event.text == "X") {
              result += "2:";
              return accept;
          }
          return reject;
      }
    }
  }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// Forward:
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "1:", "one tab");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "1:2:", "two tab");
slint_testing::send_keyboard_string_sequence(&instance, "\t");
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "1:2:1:", "three tab");

instance.set_result("".into());

// Backwards:
slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "2:", "one backtab");
slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "2:1:", "two backtab");
slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_result(), "2:1:2:", "three backtab");

Ok(())
}
}
// tests/cases/focus/popupwindow_focus.slint
mod focus_popupwindow_focus {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { LineEdit, HorizontalBox, VerticalBox } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 500px;
    height: 500px;

    out property <string> le1-text;
    out property <string> le2-text;
    out property <string> inner-text;
    out property <string> inner2-text;

    forward-focus: le1;

    le1 := LineEdit {
        width: 100%;
        x: 0px;
        y: 0px;
        edited(text) => {
            le1-text = text;
        }
    }


    le2 := LineEdit {
        width: 100%;
        x: 0px;
        y: 50px;
        edited(text) => {
            le2-text = text;
        }
        accepted(text) => {
            popup.show();
        }
    }



    popup := PopupWindow {
        width: 200px;
        height: 200px;
        x: 100px;
        y: 100px;
        forward-focus: inner-le;
        close-policy: close-on-click-outside;
        VerticalBox {
            alignment: center;
            LineEdit {
                edited(text) => {
                    inner2-text = text;
                }
            }
            inner-le := LineEdit {
                edited(text) => {
                    inner-text = text;
                }
                accepted(text) => {
                    popup.close();
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// some of these tests vary per platform because tabbing for
// focus on platforms other than macOS causes a select all
let instance = TestCase::new().unwrap();
slint_testing::send_keyboard_string_sequence(&instance, "X");
assert_eq!(instance.get_le1_text(), "X");
assert_eq!(instance.get_le2_text(), "");
assert_eq!(instance.get_inner_text(), "");
assert_eq!(instance.get_inner2_text(), "");
slint_testing::send_keyboard_string_sequence(&instance, "\tY");
assert_eq!(instance.get_le1_text(), "X");
assert_eq!(instance.get_le2_text(), "Y");
assert_eq!(instance.get_inner_text(), "");
assert_eq!(instance.get_inner2_text(), "");
slint_testing::send_keyboard_string_sequence(&instance, "\t\tZ");
assert_eq!(instance.get_le1_text(), "X");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le2_text(), "Z");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le2_text(), "YZ");
}
assert_eq!(instance.get_inner_text(), "");
assert_eq!(instance.get_inner2_text(), "");
slint_testing::send_keyboard_string_sequence(&instance, "\nA");
assert_eq!(instance.get_le1_text(), "X");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le2_text(), "Z");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le2_text(), "YZ");
}
assert_eq!(instance.get_inner_text(), "A");
assert_eq!(instance.get_inner2_text(), "");
slint_testing::send_keyboard_string_sequence(&instance, "\tB");
assert_eq!(instance.get_le1_text(), "X");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le2_text(), "Z");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le2_text(), "YZ");
}
assert_eq!(instance.get_inner_text(), "A");
assert_eq!(instance.get_inner2_text(), "B");
slint_testing::send_keyboard_string_sequence(&instance, "\tC");
assert_eq!(instance.get_le1_text(), "X");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le2_text(), "Z");
    assert_eq!(instance.get_inner_text(), "C");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le2_text(), "YZ");
    assert_eq!(instance.get_inner_text(), "AC");
}
assert_eq!(instance.get_inner2_text(), "B");
// backwards tab
slint_testing::send_keyboard_string_sequence(&instance, "\u{0019}D\u{0019}E");
assert_eq!(instance.get_le1_text(), "X");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le2_text(), "Z");
    assert_eq!(instance.get_inner_text(), "E");
    assert_eq!(instance.get_inner2_text(), "D");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le2_text(), "YZ");
    assert_eq!(instance.get_inner_text(), "ACE");
    assert_eq!(instance.get_inner2_text(), "BD");
}
slint_testing::send_keyboard_string_sequence(&instance, "\nQ");
assert_eq!(instance.get_le1_text(), "X");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le2_text(), "ZQ");
    assert_eq!(instance.get_inner_text(), "E");
    assert_eq!(instance.get_inner2_text(), "D");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le2_text(), "YZQ");
    assert_eq!(instance.get_inner_text(), "ACE");
    assert_eq!(instance.get_inner2_text(), "BD");
}
slint_testing::send_keyboard_string_sequence(&instance, "\tR");
#[cfg(not(target_vendor = "apple"))]
{
    assert_eq!(instance.get_le1_text(), "R");
    assert_eq!(instance.get_le2_text(), "ZQ");
    assert_eq!(instance.get_inner_text(), "E");
    assert_eq!(instance.get_inner2_text(), "D");
}
#[cfg(target_vendor = "apple")]
{
    assert_eq!(instance.get_le1_text(), "XR");
    assert_eq!(instance.get_le2_text(), "YZQ");
    assert_eq!(instance.get_inner_text(), "ACE");
    assert_eq!(instance.get_inner2_text(), "BD");
}

Ok(())
}
}
// tests/cases/input/swipegesturehandler2.slint
mod input_swipegesturehandler2 {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 400px;
    height: 400px;

    in-out property <string> result;
    out property swiping-sgh-with-ta <=> sgh-with-ta.swiping;
    out property swiping-sgh-wo-ta <=> sgh-wo-ta.swiping;
    out property swiping-sgh-disabled-ta <=> sgh-disabled-ta.swiping;


    // With a TouchArea
    sgh-with-ta := SwipeGestureHandler {
        width: 200px;
        height: 200px;
        x: 0px;
        y: 0px;
        Rectangle {
            background: yellow;
        }
        handle-swipe-down: true;
        handle-swipe-up: true;
        handle-swipe-left: true;
        handle-swipe-right: true;
        TouchArea {
            clicked => { result += "ta1"; }
        }
    }

    // Without a TouchArea
    sgh-wo-ta := SwipeGestureHandler {
        width: 200px;
        height: 200px;
        x: 200px;
        y: 0px;
        Rectangle {
            background: green;
        }
        handle-swipe-down: true;
        handle-swipe-up: true;
        handle-swipe-left: true;
        handle-swipe-right: true;
    }

    // With a disabled one
    sgh-disabled-ta := SwipeGestureHandler {
        width: 200px;
        height: 200px;
        x: 0px;
        y: 200px;
        Rectangle {
            background: red;
        }
        handle-swipe-down: true;
        handle-swipe-up: true;
        handle-swipe-left: true;
        handle-swipe-right: true;
        ta := TouchArea {
            enabled: false;
            clicked => { result += "ta2"; }
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition, platform::PointerEventButton};
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_result(), "");
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);


// With TouchArea
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(200);
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 50.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), true, "we should be swiping 'with-ta'");
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
slint_testing::mock_elapsed_time(50);


instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 250.0) }); //outside
assert_eq!(instance.get_swiping_sgh_with_ta(), true, "we should be swiping 'with-ta'");
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
slint_testing::mock_elapsed_time(50);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), true);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
assert_eq!(instance.get_result(), "");


// Without TouchArea
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200.0 + 100.0, 100.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(200.0 + 100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(200);
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200.0 + 100.0, 100.0) });
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200.0 + 50.0, 50.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), true, "we should be swiping 'without-ta'");
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
slint_testing::mock_elapsed_time(50);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 250.0) }); //outside
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), true);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
slint_testing::mock_elapsed_time(50);


instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200.0 + 100.0, 100.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), true);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(200.0 + 100.0, 100.0), button: PointerEventButton::Left });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
assert_eq!(instance.get_result(), "");

// With disabled TouchArea
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 200.0 + 100.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 200.0 + 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(200);
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 200.0 + 100.0) });
slint_testing::mock_elapsed_time(50);
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 200.0 + 50.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), true, "we should be swiping 'with-disabled-ta'");
slint_testing::mock_elapsed_time(50);


instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(250.0, 250.0) }); //outside
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), true);
slint_testing::mock_elapsed_time(50);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 200.0 + 100.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), true);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(100.0, 200.0 + 100.0), button: PointerEventButton::Left });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
assert_eq!(instance.get_result(), "");

// Do the click, now.
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(200);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(101.0, 101.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(101.0, 101.0), button: PointerEventButton::Left });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
assert_eq!(instance.get_result(), "ta1");
instance.set_result("".into());

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0 + 100.0, 100.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0 + 100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(200);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0 + 101.0, 101.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(100.0 + 101.0, 101.0), button: PointerEventButton::Left });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
assert_eq!(instance.get_result(), "");

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0 + 100.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0 + 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(200);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(101.0, 100.0 + 101.0) });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(101.0, 100.0 + 101.0), button: PointerEventButton::Left });
assert_eq!(instance.get_swiping_sgh_with_ta(), false);
assert_eq!(instance.get_swiping_sgh_wo_ta(), false);
assert_eq!(instance.get_swiping_sgh_disabled_ta(), false);
assert_eq!(instance.get_result(), "");



Ok(())
}
}
// tests/cases/input/toucharea_doubleclick.slint
mod input_toucharea_doubleclick {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore mousecursor
export component TestCase  {
    in-out property <int> touch1;
    in-out property <int> touch2;
    in-out property <int> touch3;
    in-out property <int> touch_double1;
    in-out property <int> touch_double2;
    in-out property <int> touch_double3;

    in-out property <string> pointer-event-test;

    TouchArea {
        x: 100phx;
        y: 100phx;
        width: 10phx;
        height: 10phx;
        clicked => { touch1+=1; }
        double-clicked => { touch_double1+=1; }
        mouse-cursor: move;
        TouchArea {
            y: 2phx;
            height: 2phx;
            x: 3phx;
            width: 4phx;
            clicked => { touch3+=1; }
            double-clicked => { touch_double3+=1; }
            mouse-cursor: default;
        }
    }
    TouchArea {
        x: 100phx;
        y: 100phx;
        width: 5phx;
        height: 5phx;
        mouse-cursor: pointer;
        clicked => {
            pointer-event-test += "click:";
            touch2+=1;
        }
        double-clicked => {
            pointer-event-test += "double_click:";
            touch_double2+=1;
        }
        pointer-event(e) => {
            if (e.kind == PointerEventKind.cancel) {
                pointer-event-test += "cancel.";
            } else if (e.kind == PointerEventKind.up) {
                pointer-event-test += "up.";
            } else if (e.kind == PointerEventKind.down) {
                pointer-event-test += "down.";
            } else if (e.kind == PointerEventKind.move) {
                pointer-event-test += "move.";
            } else {
                pointer-event-test += "err.";
            }
            if (e.button == PointerEventButton.right) {
                pointer-event-test += "right";
            } else if (e.button == PointerEventButton.left) {
                pointer-event-test += "left";
            } else if (e.button == PointerEventButton.middle) {
                pointer-event-test += "middle";
            } else if (e.button == PointerEventButton.back) {
                pointer-event-test += "back";
            } else if (e.button == PointerEventButton.forward) {
                pointer-event-test += "forward";
            } else if (e.button == PointerEventButton.other) {
                pointer-event-test += "other";
            } else {
                pointer-event-test += "???";
            }
            if (e.modifiers.control) {
                pointer-event-test += "(ctrl)";
            }
            if (e.modifiers.shift) {
                pointer-event-test += "(shift)";
            }
            if (e.modifiers.meta) {
                pointer-event-test += "(meta)";
            }
            if (e.modifiers.alt) {
                pointer-event-test += "(alt)";
            }
            pointer-event-test += ":";
        }
    }
}


}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Issue #8552 : "spam" the touch area shouldn't cause overflow
let instance = TestCase::new().unwrap();
for _ in 0..600 {
    slint_testing::send_mouse_click(&instance, 103.0, 103.0);
    slint_testing::mock_elapsed_time(50);
}

assert_eq!(instance.get_touch1(), 0);
assert_eq!(instance.get_touch2(), 600);
assert_eq!(instance.get_touch3(), 0);
assert_eq!(instance.get_touch_double1(), 0);
assert_eq!(instance.get_touch_double2(), 300);
assert_eq!(instance.get_touch_double3(), 0);

Ok(())
}
}
// tests/cases/issues/issue_10321_tab_focus_flickable_clip.slint
mod issues_issue_10321_tab_focus_flickable_clip {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore backtab

// Same as issue_10321_tab_focus_flickable but with the Flickable
// inside a clip:true container. Also tests that a visible:false
// Flickable's items are skipped during tab navigation.

export component TestCase inherits Window {
    width: 120px;
    height: 110px;

    out property <int> focused-index: -1;

    Rectangle {
        clip: true;
        width: 100%;
        height: 100%;

        flick := Flickable {
            width: 100%;
            height: 100%;
            content-height: 420px;

            VerticalLayout {
                width: parent.width;
                spacing: 10px;

                for _[index] in [0, 1, 2, 3, 4, 5] : FocusScope {
                    width: 100%;
                    height: 60px;
                    focus-gained(_) => { root.focused-index = index; }

                    Rectangle {
                        width: 100%;
                        height: 100%;
                        background: index == 0 ? red
                            : index == 1 ? orange
                            : index == 2 ? yellow
                            : index == 3 ? green
                            : index == 4 ? blue
                            : purple;
                    }
                }
            }
        }
    }

    // Items inside a visible:false Flickable must not receive tab focus.
    Flickable {
        visible: false;
        content-height: 200px;
        FocusScope {
            height: 60px;
            focus-gained(_) => { root.focused-index = 100; }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_focused_index(), -1);

for i in 0..=5 {
    slint_testing::send_keyboard_string_sequence(&instance, "\t");
    assert_eq!(instance.get_focused_index(), i, "tab to item {i}");
}
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert_eq!(instance.get_focused_index(), 0, "tab wraps to item 0");

for i in (0..=5).rev() {
    slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
    assert_eq!(instance.get_focused_index(), i, "backtab to item {i}");
}
slint_testing::send_keyboard_string_sequence(&instance, "\u{19}");
assert_eq!(instance.get_focused_index(), 5, "backtab wraps to item 5");

Ok(())
}
}
// tests/cases/issues/issue_11095_listview_twoway_global.slint
mod issues_issue_11095_listview_twoway_global {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test that two-way binding between a ListView's content-y and a global property
// compiles and works correctly (issue #11095).

import { ListView } from "std-widgets.slint";

export global GlobalInfo {
    in-out property <length> saved-content-y;
}

export component TestCase inherits Window {
    width: 300px;
    height: 200px;

    in-out property <length> test-content-y <=> GlobalInfo.saved-content-y;

    lv := ListView {
        content-y <=> GlobalInfo.saved-content-y;
        for i in [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]: Rectangle {
            height: 100px;
            background: mod(i, 2) == 0 ? blue : red;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// Initially content-y should be 0
assert_eq!(instance.get_test_content_y(), 0.);

// Set the global property and verify it propagates to the ListView
instance.set_test_content_y(-150.0);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_test_content_y(), -150.);

Ok(())
}
}
// tests/cases/issues/issue_12944_gridlayout_empty_repeater.slint
mod issues_issue_12944_gridlayout_empty_repeater {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Regression test for #12944: clicking a repeated item inside a GridLayout that
// empties its model must not panic while reading the now-empty layout cache.

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;
    in-out property <[string]> items: ["a"];
    out property <int> count: items.length;
    GridLayout {
        for item in items: TouchArea {
            clicked => { items = []; }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_count(), 1);
slint_testing::send_mouse_click(&instance, 50., 50.);
assert_eq!(instance.get_count(), 0);

Ok(())
}
}
// tests/cases/issues/issue_4884_show_popup.slint
mod issues_issue_4884_show_popup {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component DialogBox inherits Rectangle {
    callback show-dialog();

    show-dialog() => {
        dialog.show();
    }

    dialog := PopupWindow { }
}

export component TestCase inherits Window {
    height: 30px;
    width: 30px;
    dialog := DialogBox { }
    TouchArea {
        clicked => {
            dialog.show-dialog();
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 5., 5.);

Ok(())
}
}
// tests/cases/issues/issue_9722_popup_panic.slint
mod issues_issue_9722_popup_panic {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    property <bool> condition: true;
    in property <bool> condition-2: true;

    TouchArea {
        clicked => {
            popup.show();
        }
        popup := PopupWindow {
            width: root.width;
            height: root.height;
            h := HorizontalLayout {
                if condition: Rectangle {
                    background: yellow;
                    if condition-2 : TouchArea {
                        clicked => {
                            condition = false;
                            debug(h.preferred-width);
                            popup.close();
                        }
                    }
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 10., 16.);
slint_testing::send_mouse_click(&instance, 10., 16.);
slint_testing::send_mouse_click(&instance, 10., 16.);

Ok(())
}
}
// tests/cases/layout/issue_1057_listview_subcomponent_height.slint
mod layout_issue_1057_listview_subcomponent_height {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView  } from "std-widgets.slint";

component MyListItem inherits Rectangle {
    callback clicked <=> ta.clicked;
    in-out property <string> string;

    height: 100px;

    Text {
        x:0;y:0;
        text: string;
    }

    ta := TouchArea {  }
}

export component TestCase inherits Window {
    width: 300px;
    height: 500px;

    in-out property <string> value;

    HorizontalLayout {
        lv := ListView {
            for string in [ "Blue", "Red", "Green", "Yellow", "Black", "White", "Magenta", "Cyan"] : my := MyListItem {
                string: string;
                clicked => { value = string; }
            }
        }
    }
    in-out property <int> content-height: lv.content-height / 1px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 5., 205.);
assert_eq!(instance.get_value(), "Green");
assert_eq!(instance.get_content_height(), 800);

Ok(())
}
}
// tests/cases/layout/override_from_parent.slint
mod layout_override_from_parent {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component ComboBox inherits Rectangle {
    min-width: 60px;
}

component SubComp1 inherits Rectangle {
    HorizontalLayout {
        ComboBox {
            width: 200px;
        }
    }
}

component SubComp2 inherits HorizontalLayout {
    ComboBox {
        width: 200px;
    }
}

component SubComp3 inherits HorizontalLayout {
    max-width: 500px;
    Rectangle { }
}

component SubComp4 inherits SubComp1 {}


export component TestCase inherits Rectangle {
    width: 300phx;
    height: 300phx;

    sc1 := SubComp1 {}
    sc2 := SubComp2 {}
    // FIXME: the HorizontalLayout is required here because the sc3.max-width takes the existing binding instead of being re-materialized
    sc3 := HorizontalLayout { SubComp3 { width: 200px; } }
    sc4 := SubComp4 {}
    out property<bool> test: sc1.min-width == 200px && sc2.min-width == 200px && sc3.max-width == 200px && sc4.min-width == 200px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/models/for.slint
mod models_for {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component ExtraComponent inherits Rectangle {
    for x in [{a: "0"}, {a: "1"}] : Text { x:0;y:0; text: x.a; }
}


component Extra2 inherits Rectangle {
    in-out property<int> top_level;
    in-out property<int> value;
    callback update_value;
    for aaa[r] in [[10, top_level], [2, 3]] : blah := Rectangle {
        y:0;
        width: parent.width;
        height: root.height;
        property <int> some_value: 1000;
        for bb[l] in aaa : TouchArea {
            property <int> some_value: 1515;
            width: 10phx;
            height: 10phx;
            x: r*10phx;
            y: l*10phx;
            clicked => {
                value += bb + blah.some_value;
                update_value();
            }
        }
    }
}

export component TestCase inherits Rectangle {
    width: 100phx;
    height: 100phx;
    background: white;
    in-out property<float> top_level: 42;
    in-out property<int> value: 0;

   for pp[idx] in 5: Rectangle {
        s := Rectangle {
            property<length> within: 88phx;
            x: 2phx * idx;
            y: 200phx * pp;
            width: s.within;
            height: top_level * 1phx;
            for nested in [1phx] : Rectangle {
                x : s.width + top_level * 1phx + nested;
            }
        }
    }

    for pp[idx] in [1,3,2]: Rectangle {
        x: idx * 1phx;
        y: 25phx * pp;
    }

    for pp[idx] in ["1","3","2"]: Rectangle {
        x: idx * 1phx;
        Text { x:0;y:0; text: pp; }
    }

    for pp in [{a: 12, b: "aa", c: {a: #00f}}, {a: 13, b: "cc", c: { a: #f00}}]: Text {
        y:0;
        x: pp.a * 1phx;
        text: pp.b;
        color: pp.c.a;
        ExtraComponent {
        }
    }
    Extra2 {
        y:0;
        width: parent.width;
        height: root.height;
        top_level: top_level;
        update_value => {
            value = self.value;
        }
    }

    in-out property<[{a: int}]> m;
    for x in m : TouchArea {
        y:0;
        width: parent.width;
        height: root.height;
        clicked => {
            value = x.a;
        }
    }

    // issue #2977
    for v in value + value : Text { x:0;y:0; text: v; }
}




}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_value(), 1010);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_value(), 2013);

slint_testing::send_mouse_click(&instance, 5., 15.);
assert_eq!(instance.get_value(), 3000+13+42);


Ok(())
}
}
// tests/cases/models/if_dirty.slint
mod models_if_dirty {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test for 3953

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;

    in property<int> value: 42;
    in-out property <string> r;

    if value > 0 : TouchArea {
        property <int> cL;
        width: 50%;
        x: 0px;
        clicked => {
            cL += 1;
            r += "clickL(" + cL + ").";
        }
        init => {
            r += "initL(" + cL + ").";
        }

    }

    if value.mod(2) == 0 : TouchArea {
        property <int> cR;
        width: 50%;
        x: parent.width - self.width;
        clicked => {
            cR += 1;
            r += "clickR(" + cR + ").";
        }
        init => {
            r += "initR(" + cR + ").";
        }
    }

}





}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_r(), "initL(0).initR(0).clickL(1).");
slint_testing::send_mouse_click(&instance, 95., 5.);
assert_eq!(instance.get_r(), "initL(0).initR(0).clickL(1).clickR(1).");
instance.set_r("".into());

instance.set_value(-42);
assert_eq!(instance.get_r(), "");
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_r(), "");
slint_testing::send_mouse_click(&instance, 95., 5.);
assert_eq!(instance.get_r(), "clickR(2).");
instance.set_r("".into());

instance.set_value(48);
assert_eq!(instance.get_r(), "");
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_r(), "initL(0).clickL(1).");
slint_testing::send_mouse_click(&instance, 95., 5.);
assert_eq!(instance.get_r(), "initL(0).clickL(1).clickR(3).");
instance.set_r("".into());

instance.set_value(49);
assert_eq!(instance.get_r(), "");
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_r(), "clickL(2).");
slint_testing::send_mouse_click(&instance, 95., 5.);
assert_eq!(instance.get_r(), "clickL(2).");

Ok(())
}
}
// tests/cases/models/listview_model_change.slint
mod models_listview_model_change {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// This test case verifies that the listview updates its layout / geometry when the
// entire model changes. This test works by triggering layout updates by simulating
// mouse clicks, which results in item tree traversal and ensure_updated_listview
// calls, similar to when painting. The actual model change is triggered via simulated
// mouse clicks into the touch area further down.
// Note: The C++ test uses the same test method, but due to its differing implementation
// it's not testing the same code path.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    in-out property<length> content-height: lv.content-height;
    in-out property<[length]> fixed-height-model: [100px, 0px];

    lv := ListView {
        for fixed-height in fixed-height-model: Rectangle {
            background: blue;
            height: fixed-height;
        }
    }

    TouchArea {
        y: 50px;
        clicked => {
            fixed-height-model = [200px];
        }
    }
}



}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// Send an initial click to traverse the item tree and force a listview
// layout.
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_content_height(), 100.);

// Trigger the mouse area to change the model
slint_testing::send_mouse_click(&instance, 5., 55.);

// Send a second click to force an item tree traversal and listview update
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_content_height(), 200.);

Ok(())
}
}
// tests/cases/models/repeated_access_to_parent_items.slint
mod models_repeated_access_to_parent_items {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Reaching an item of an enclosing component from a repeated element is fallible, because that
// component may be gone while the repeated element runs (see
// repeater_removed_while_handling_event.slint). Exercise the builtins that need an ItemRc from
// inside a repeater, where the parent is alive: focus is covered by the other two test cases.

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    out property <bool> all-ok: ta-clicked && asc == txt.font-metrics.ascent
        && abs.x == 5px && abs.y == 7px
        && pt == pa.point-at(0.5) && ang == pa.angle-at(0.5);
    out property <bool> ta-clicked;

    ti := TextInput { x: 5px; y: 7px; width: 50px; height: 20px; }
    txt := Text { x: 0px; y: 30px; text: "hello"; }
    cm := ContextMenuArea {
        x: 0px;
        y: 60px;
        width: 50px;
        height: 20px;
        Menu {
            MenuItem { title: "a"; }
        }
    }
    pop := PopupWindow { width: 20px; height: 20px; Text { text: "p"; } }
    pa := Path {
        MoveTo { x: 0; y: 0; }
        LineTo { x: 10; y: 10; }
    }

    for _idx in 1: TouchArea {
        x: 200px;
        y: 200px;
        width: 10px;
        height: 10px;
        clicked => {
            root.asc = txt.font-metrics.ascent;
            ti.select-all();
            ti.set-selection-offsets(0, 1);
            root.abs = ti.absolute-position;
            root.pt = pa.point-at(0.5);
            root.ang = pa.angle-at(0.5);
            cm.show({ x: 0, y: 0 });
            pop.show();
            root.ta-clicked = true;
        }
    }

    out property <length> asc;
    out property <Point> abs;
    out property <Point> pt;
    out property <angle> ang;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 205., 205.);
assert!(instance.get_all_ok());

Ok(())
}
}
// tests/cases/models/write_to_model_listview.slint
mod models_write_to_model_listview {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView } from "std-widgets.slint";

export component TestCase {
    width: 300phx;
    height: 300phx;
    in-out property<[int]> model: [0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30];

    function assert(cond: bool, error: string) {
        if (!cond && root.error == "") {
            root.error = error;
        }
    }

    out property <int> clicked;
    out property <string> error;

    ListView {
        content-y: -530px;
        for val[i] in model: TouchArea {
            height: 100px;
            clicked => {
                assert(i == 6, "i = " + i + " ≠ 6");
                assert(val == 6, "val = " + val + " ≠ 6");
                val += 100;
                assert(val == 106, "val = " + val + " ≠ 106");
                model[i] += 1000;
                assert(val == 1106, "val = " + val + " ≠ 1106");
                root.clicked = val;
            }
        }
    }

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 50., 155.);
assert_eq!(instance.get_error().as_str(), "");
assert_eq!(instance.get_clicked(), 1106);

Ok(())
}
}
// tests/cases/popups/contextmenu_in_repeater.slint
mod popups_contextmenu_in_repeater {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]

// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { AboutSlint, Button } from "std-widgets.slint";


export global The_Global {
    in-out property <string> filename: "foo.txt";
}

component Issue9319 inherits Rectangle {
    callback activated(string);
    i9319 := ContextMenuArea {
        Menu {
            MenuItem {
                title: "Issue8319";
                activated => root.activated(self.title);
            }
        }
    }
}



export component TestCase inherits Window {
    in-out property <string> app_title: "Application";

    in property <bool> condition: true;

    width: 875px;
    height: 700px;
    HorizontalLayout {
        for model in 4 : Rectangle {
            ContextMenuArea {
                Menu {
                    MenuItem {
                        title: "Entry1";
                        activated => { debug("Entry1"); }
                    }
                    if true: Menu {
                        title: "Entry2";
                        MenuItem {
                            title: "New";
                            activated => { debug("New", model); }
                        }
                        MenuItem {
                            title: "Save " + The_Global.filename;
                        }
                        MenuSeparator {}
                        MenuItem {
                            title: "Exit " + app_title;
                            activated => {
                                app_title = "Exited " + model;
                            }
                        }
                        MenuItem {
                            property <physical-length> scale_factor: 25px;
                            title: "Scale factor " + scale_factor/1phx;

                        }
                    }
                }
            }
        }
        if condition: Issue9319 {
            activated(title) => {
                app_title = title;
            }
        }
    }

    out property <bool> test: true;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition, SharedString, platform::Key};
let instance = TestCase::new().unwrap();
assert!(instance.get_test());
// Right click to open the menu
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(400.0, 400.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(400.0, 400.0), button: PointerEventButton::Right });
// navigate to exit
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::UpArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::RightArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::DownArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::DownArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::DownArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::Return));
assert_eq!(instance.get_app_title(), "Exited 2");

// Test for Issue8319
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(750.0, 100.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(751.0, 200.0), button: PointerEventButton::Right });
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::DownArrow));
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::Return));
assert_eq!(instance.get_app_title(), "Issue8319");


Ok(())
}
}
// tests/cases/popups/contextmenu_toucharea_child.slint
mod popups_contextmenu_toucharea_child {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component RightDownRecorder inherits TouchArea {
    in property <string> name;
    callback recorded(string);
    pointer-event(event) => {
        if event.kind == PointerEventKind.down && event.button == PointerEventButton.right {
            recorded(name);
        }
    }
}

export component TestCase inherits Window {
    in-out property <string> result;
    out property <bool> child-has-hover: child.has-hover;

    width: 800px;
    height: 800px;

    ContextMenuArea {
        x: 0px;
        y: 0px;
        width: 200px;
        height: 200px;
        Menu {
            MenuItem {
                title: "Child";
                activated => { result += "child-menu"; }
            }
        }
        child := RightDownRecorder {
            name: "child-down";
            recorded(name) => { result += name; }
        }
    }

    ContextMenuArea {
        x: 200px;
        y: 0px;
        width: 200px;
        height: 200px;
        Menu {
            MenuItem {
                title: "Behind";
                activated => { result += "behind-menu"; }
            }
        }
    }

    RightDownRecorder {
        x: 200px;
        y: 0px;
        width: 200px;
        height: 200px;
        name: "sibling-down";
        recorded(name) => { result += name; }
    }

    ContextMenuArea {
        x: 0px;
        y: 200px;
        width: 200px;
        height: 200px;
        enabled: false;
        Menu {
            MenuItem {
                title: "Disabled";
                activated => { result += "disabled-menu"; }
            }
        }
        RightDownRecorder {
            name: "disabled-down";
            recorded(name) => { result += name; }
        }
    }

    ContextMenuArea {
        x: 200px;
        y: 200px;
        width: 200px;
        height: 200px;
        Menu {
            MenuItem {
                title: "Outer";
                activated => { result += "outer-menu"; }
            }
        }
        ContextMenuArea {
            Menu {
                MenuItem {
                    title: "Inner";
                    activated => { result += "inner-menu"; }
                }
            }
            RightDownRecorder {
                name: "nested-down";
                recorded(name) => { result += name; }
            }
        }
    }

    out property <bool> test: true;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();
assert!(instance.get_test());

let click = |x: f32, y: f32, button: PointerEventButton| {
    let position = LogicalPosition::new(x, y);
    instance.window().dispatch_event(WindowEvent::PointerPressed { position, button });
    instance.window().dispatch_event(WindowEvent::PointerReleased { position, button });
};
// Right-clicks at (x, y), then left-clicks where the first menu entry would be.
let open_menu_and_pick_first = |x: f32, y: f32| {
    click(x, y, PointerEventButton::Right);
    click(x + 10., y + 10., PointerEventButton::Left);
    let result = instance.get_result();
    instance.set_result("".into());
    result
};

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
assert!(instance.get_child_has_hover());
click(100., 100., PointerEventButton::Right);
assert_eq!(instance.get_result(), "");
assert!(!instance.get_child_has_hover());
click(110., 110., PointerEventButton::Left);
assert_eq!(instance.get_result(), "child-menu");
instance.set_result("".into());

assert_eq!(open_menu_and_pick_first(300., 100.), "sibling-down");
assert_eq!(open_menu_and_pick_first(100., 300.), "disabled-down");
assert_eq!(open_menu_and_pick_first(300., 300.), "inner-menu");

Ok(())
}
}
// tests/cases/popups/popupwindow_clipped.slint
mod popups_popupwindow_clipped {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 500px;
    height: 500px;

    out property <bool> popup-open: false;
    out property <length> window-width: self.width;
    out property <length> window-height: self.width;

    Rectangle {
        background: blue;
    }

    callback show-popup();
    show-popup => {
        popup.show();
    }

    // Manual testing
    TouchArea {
        clicked => {
            popup.show();
        }
    }

    popup := PopupWindow {
        x: 0;
        y: root.height - 20px;
        width: 200px;
        height: 200px;

        init => {
            root.popup-open = true;
        }

        Rectangle {
            background: red;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
let inner =  slint_testing::WindowInner::from_pub(&instance.window());
instance.window().set_size(slint::PhysicalSize::new(500, 500));

slint_testing::mock_elapsed_time(50000);

assert_eq!(instance.get_window_width(), 500.);
assert_eq!(instance.get_window_height(), 500.);
assert_eq!(instance.get_popup_open(), false);

instance.invoke_show_popup();

assert_eq!(instance.get_popup_open(), true);
assert_eq!(inner.active_popups().len(), 1, "We have one open popup");

let popups = inner.active_popups();
if let slint_testing::PopupWindowLocation::ChildWindow(loc) = &popups.first().unwrap().location {
    assert_eq!(loc.x, 0.);
    assert_eq!(loc.y, 500. - 200., "The popup was moved up because otherwise it would clip");
}else {
    assert!(false, "The popup is expected to be a ChildWindow");
};

Ok(())
}
}
// tests/cases/popups/popupwindow_close_policy_inherited.slint
mod popups_popupwindow_close_policy_inherited {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


component DerivesNoClose inherits PopupWindow {
    close-policy: no-auto-close;
}

component DerivesNoCloseLegacy inherits PopupWindow {
    close-on-click: false;
}

component DerivesAutoClose inherits DerivesNoClose {
    close-on-click: true;
}

component DerivesDerivesNoClose inherits DerivesNoClose {
}


export component TestCase {
    width: 300px;
    height: 300px;

    in-out property <bool> popup-created;
    in-out property <int> click-count;
    in-out property <int> popup-selector: 0;
    in-out property <int> popup-clicked;
    out property <length> last-underneath-mouse-x: ta.mouse-x;
    out property <length> last-underneath-mouse-y: ta.mouse-y;

    callback do-close;
    do-close => {
        close-from-outside.close();
    }

    default-popup := DerivesAutoClose {
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        Text {
            text: "I'm a default";
        }
        init => {
            root.popup-created = true;
        }

        TouchArea {
            width: 7px; x: 0px;
            clicked => {
                popup-clicked += 1;
            }
        }
    }

    self-closing-popup := DerivesDerivesNoClose {
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        Text {
            text: "I'm a self-closing popup";
        }
        TouchArea {
            clicked => {
                self-closing-popup.close();
            }
        }
        init => {
            root.popup-created = true;
        }
    }

    close-from-outside := DerivesAutoClose {
        close-policy: no-auto-close;
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        Text {
            text: "I'm a popup that only close from outside";
        }
        TouchArea {
            clicked => {
                popup-clicked += 1000;
            }
        }
        init => {
            root.popup-created = true;
        }
    }

    close-click-outside := DerivesNoCloseLegacy {
        x: 10px;
        y: 10px;
        width: parent.width - 20px;
        height: parent.height - 20px;
        close-policy: close-on-click-outside;
        Text {
            text: "I close on outside click";
        }
        init => {
            root.popup-created = true;
        }

        TouchArea {
            width: 7px; x: 0px;
            clicked => {
                popup-clicked += 2;
            }
        }
    }

    ta := TouchArea {
        clicked => {
            root.click-count = root.click-count + 1;
            if (root.popup-selector == 0) {
                root.popup-selector = 4;
                default-popup.show();
            } else if (root.popup-selector == 1) {
                root.popup-selector = 4;
                self-closing-popup.show();
            } else if (root.popup-selector == 2) {
                root.popup-selector = 4;
                close-from-outside.show();
            } else if (root.popup-selector == 3) {
                root.popup-selector = 4;
                close-click-outside.show();
            }
        }
    }
}

}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();

assert_eq!(instance.get_click_count(), 0);
assert_eq!(instance.get_popup_created(), false);

// --------- Default popup
instance.set_popup_selector(0);
instance.set_popup_created(false);
instance.set_click_count(0);
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 0);

// Click to close
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 1);

// --------- Default popup but verify closed on press when outside
instance.set_popup_selector(0);
instance.set_popup_created(false);
instance.set_click_count(0);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_last_underneath_mouse_x(), 15.);
assert_eq!(instance.get_last_underneath_mouse_y(), 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 1);

// mouse grabbed, underneath won't notice
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1.0, 1.0) });
assert_eq!(instance.get_last_underneath_mouse_x(), 15.);
assert_eq!(instance.get_last_underneath_mouse_y(), 15.);

// press should close
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(1.0, 1.0), button: PointerEventButton::Left });

// if it was closed, the underneath should receive the move event
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(12.0, 12.0) });
assert_eq!(instance.get_last_underneath_mouse_x(), 12.);
assert_eq!(instance.get_last_underneath_mouse_y(), 12.);

slint_testing::mock_elapsed_time(50);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(12.0, 12.0), button: PointerEventButton::Left });

assert_eq!(instance.get_click_count(), 1);

// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 1);

// --------- Popup with close-policy: no-auto-close
instance.set_popup_selector(1);
instance.set_popup_created(false);
instance.set_click_count(0);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 1);

// Click outside, nothing happens
slint_testing::send_mouse_click(&instance, 1., 1.);
assert_eq!(instance.get_click_count(), 1);
// Click outside again, nothing happens
slint_testing::send_mouse_click(&instance, 295., 295.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1);

// Click on the popup, it's registered and the custom TouchArea calls close()
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);

// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 1);

// --------- Popup with close-policy: no-auto-close closed externally
instance.set_popup_selector(2);
instance.set_popup_created(false);
instance.set_click_count(0);
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 1);

// Press esc nothing happen
slint_testing::send_keyboard_string_sequence(&instance, "\u{001b}");
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1001);

// Click outside, nothing happens
slint_testing::send_mouse_click(&instance, 1., 1.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 1001);

// Click on the popup, it's registered but nothing is done
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 2001);
// Click again to verify that it was _not_ closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_clicked(), 3001);

// Close manually and verify that subsequent click is passed through
instance.invoke_do_close();
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_click_count(), 2);
instance.invoke_do_close();
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 3);
assert_eq!(instance.get_popup_clicked(), 3001);


// --------- Close outside click  popup
instance.set_popup_selector(3);
instance.set_popup_created(false);
instance.set_click_count(0);
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 3001);

// click inside
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_popup_clicked(), 3003);

// Click outside to close
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_click_count(), 1);
// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_click_count(), 2);
assert_eq!(instance.get_popup_clicked(), 3003);


// --------- Close outside click popup by esc
instance.set_popup_selector(3);
instance.set_click_count(0);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_click_count(), 1);

// click inside
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_popup_clicked(), 3005);

// close by esc
slint_testing::send_keyboard_string_sequence(&instance, "\u{001b}");
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 2);


Ok(())
}
}
// tests/cases/popups/popupwindow_in_conditional.slint
mod popups_popupwindow_in_conditional {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A popup nested in a conditional (or repeated) element must still get its layout constraints, so
// that it is laid out at the right size and can be interacted with.

export global Properties {
    in-out property <int> inner-clicks: 0;
    in-out property <length> popup-width: -1px;
    in-out property <length> popup-height: -1px;
}

export component TestCase {
    in property <bool> show-popup-area: true;

    width: 200px;
    height: 200px;

    if show-popup-area: TouchArea {
        clicked => {
            popup.show();
        }
        popup := PopupWindow {
            x: 0px;
            y: 0px;
            width: 100px;
            height: 100px;
            close-policy: PopupClosePolicy.no-auto-close;
            init => {
                Properties.popup-width = self.width;
                Properties.popup-height = self.height;
            }
            TouchArea {
                clicked => {
                    Properties.inner-clicks += 1;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::platform::WindowEvent;
use slint::platform::PointerEventButton;
use slint::LogicalPosition;

let instance = TestCase::new().unwrap();
let window = instance.window();
window.set_size(slint::PhysicalSize::new(200, 200));

let click = |x: f32, y: f32| {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    window.dispatch_event(WindowEvent::PointerMoved { position });
    slint_testing::mock_elapsed_time(100);
};

assert_eq!(instance.global::<Properties<'_>>().get_inner_clicks(), 0);

// Click outside the (not yet shown) popup area to open the popup via the conditional TouchArea.
click(150., 150.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 100.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), 100.);
assert_eq!(instance.global::<Properties<'_>>().get_inner_clicks(), 0);

// The popup covers (0,0)-(100,100). Clicking inside only reaches its TouchArea if it was laid out.
click(50., 50.);
assert_eq!(instance.global::<Properties<'_>>().get_inner_clicks(), 1);

Ok(())
}
}
// tests/cases/popups/popupwindow_nested.slint
mod popups_popupwindow_nested {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button } from "std-widgets.slint";



// reimplements ComboBox so it doesn't depend on the style
// (taken from the printerdemo)
export component ComboBox inherits Rectangle {
    in-out property <string> value: "aaaaaa";
    in property <[string]> model: ["aaaaaa", "bbbbbb", "cccccc"];
    callback selected(string);
    border-radius: 3px;
    border-width: 2px;
    border-color: yellow;
    height: 35px;
    min-width: label.x + label.width + i.width;

    label := Text {
        vertical-alignment: center;
        horizontal-alignment: left;
        text <=> root.value;
        height: 100%;
        x: 12px;
    }

    i := Text {
        width: self.preferred-width;
        x: parent.width - self.width - 5px;
        text: "▼";
    }

    TouchArea {
        clicked => {
            popup.show();
        }

        width: 100%;
        height: 100%;
    }

    popup := PopupWindow {
        x: 0;
        y: root.height;
        width: root.width;

        Rectangle {
            background: #eee;
            border-radius: 3px;
            border-width: 2px;
            border-color: yellow;
        }

        VerticalLayout {
            spacing: 6px;
            padding: 3px;

            for value in root.model: Rectangle {
                border-radius: 3px;
                background: item-area.has-hover ? #eef : #fff;
                height: 25px;

                HorizontalLayout {
                    Text {
                        horizontal-alignment: center;
                        vertical-alignment: center;
                        text: value;
                        color: black;
                    }
                }

                item-area := TouchArea {
                    clicked => {
                        root.value = value;
                        root.selected(value);
                    }
                }
            }
        }
    }
}

global MyGlobalProperty {
    in-out property <bool> close: false;
}

export component TestCase inherits Window {
    width: 400px;
    height: 400px;

    in-out property <string> result;

    callback show-popup2();
    show-popup2 => {
        popup2.show();
    }

    callback close-popup2();
    close-popup2 => {
        debug("Set close property");
        MyGlobalProperty.close = true;
    }

    TouchArea {
        clicked => {
            result += "Root";
        }
    }

    VerticalLayout {
        alignment: start;
        HorizontalLayout {
            Button {
                text: "Open Popup1";
                clicked => {
                    popup1.show();
                }
            }

            Button {
                text: "Open Popup2";
                clicked => {
                    popup2.show();
                }
            }
        }
    }

    popup1 := PopupWindow {
        x: 200px;
        y: 50px;

        Rectangle {
            border-width: 1px;
            border-color: green;
            background: red;
        }

        VerticalLayout {
            padding: 3px;
            ComboBox {
                model: ["First", "Second", "Third"];
                selected(value) => {
                    result += value;
                }
            }

            TouchArea {
                height: 20px;
                clicked => {
                    result += "P1";
                }
            }
        }

        close-policy: close-on-click-outside;
    }

    popup2 := PopupWindow {
        x: 20px;
        y: 200px;
        width: 350px;

        in property <bool> closing: MyGlobalProperty.close;
        changed closing => {
            debug("Close popup2");
            result += "P3";
            self.close();
        }

        init => {
            result += "P2";
        }

        Rectangle {
            border-width: 1px;
            border-color: pink;
            background: orange;
        }

        VerticalLayout {
            padding: 3px;
            ComboBox {
                model: ["Aaaa", "Bbbb", "Cccc"];
                selected(value) => {
                    result += value;
                }
            }

            HorizontalLayout {
                Button {
                    text: "close this";
                    clicked => {
                        result += "C2";
                        popup2.close();
                    }
                }

                Button {
                    text: "open popup1";
                    clicked => {
                        result += "O1";
                        popup1.show();
                    }
                }
            }
        }

        close-policy: no-auto-close;
    }
}

}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
#[allow(unused)]
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

// open popup1
slint_testing::send_mouse_click(&instance, 10., 10.);

// check P1 is open
slint_testing::send_mouse_click(&instance, 210., 90.);
assert_eq!(instance.get_result(), "P1");
instance.set_result("".into());

// click outside
slint_testing::send_mouse_click(&instance, 20., 310.);
assert_eq!(instance.get_result(), "");
slint_testing::send_mouse_click(&instance, 20., 310.);
assert_eq!(instance.get_result(), "Root");
instance.set_result("".into());

// open popup2
slint_testing::send_mouse_click(&instance, 210., 10.);
// go in the popup2 combobox
slint_testing::send_mouse_click(&instance, 40., 210.);
slint_testing::send_mouse_click(&instance, 40., 210. + 40.);
assert_eq!(instance.get_result(), "P2Aaaa");
instance.set_result("".into());

// "close this"
slint_testing::send_mouse_click(&instance, 40., 210. + 40.);
assert_eq!(instance.get_result(), "C2");
instance.set_result("".into());

// open popup1
slint_testing::send_mouse_click(&instance, 10., 10.);

// open P1 combobox and select first
slint_testing::send_mouse_click(&instance, 210., 60.);
slint_testing::send_mouse_click(&instance, 210., 60. + 40.);
assert_eq!(instance.get_result(), "First");
instance.set_result("".into());

// open it again
slint_testing::send_mouse_click(&instance, 210., 60.);

// click outside closes the combobox
slint_testing::send_mouse_click(&instance, 20., 310.);
assert_eq!(instance.get_result(), "");

// but P1 is still open
slint_testing::send_mouse_click(&instance, 210., 90.);
assert_eq!(instance.get_result(), "P1");
instance.set_result("".into());

// click outside closes P1
slint_testing::send_mouse_click(&instance, 20., 310.);
assert_eq!(instance.get_result(), "");

// open popup2
slint_testing::send_mouse_click(&instance, 210., 10.);
assert_eq!(instance.get_result(), "P2");

// open its combobox
slint_testing::send_mouse_click(&instance, 40., 210.);

// click outside closes it
slint_testing::send_mouse_click(&instance, 210., 90.);
assert_eq!(instance.get_result(), "P2");

// but P2 is still open, so open its combobox again
slint_testing::send_mouse_click(&instance, 40., 210.);
slint_testing::send_mouse_click(&instance, 40., 210. + 40.);
assert_eq!(instance.get_result(), "P2Aaaa");
instance.set_result("".into());

// open popup1 from popup2
slint_testing::send_mouse_click(&instance, 300., 210. + 40.);
assert_eq!(instance.get_result(), "O1");
instance.set_result("".into());

// check P1 is open
slint_testing::send_mouse_click(&instance, 210., 90.);
assert_eq!(instance.get_result(), "P1");
instance.set_result("".into());

// by opening P1, P2 should be automatically closed
slint_testing::send_mouse_click(&instance, 40., 210.);
assert_eq!(instance.get_result(), "");
slint_testing::send_mouse_click(&instance, 40., 210.);
assert_eq!(instance.get_result(), "Root");
instance.set_result("".into());

// open popup1
slint_testing::send_mouse_click(&instance, 10., 10.);

// close popup1 by esc
slint_testing::send_keyboard_string_sequence(&instance, "\u{001b}");

// check P1 is closed
slint_testing::send_mouse_click(&instance, 210., 90.);
assert_eq!(instance.get_result(), "Root");
instance.set_result("".into());

Ok(())
}
}
// tests/cases/popups/popupwindow_position.slint
mod popups_popupwindow_position {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Check that the position of the popup can be changed

import { Button, VerticalBox, HorizontalBox } from "std-widgets.slint";

export global Properties {
    in-out property <bool> popup-initialized: false;
    in-out property <length> popup-x: -1px;
    in-out property <length> popup-y: -1px;
    in-out property <length> popup-width: -1px;
    in-out property <length> popup-height: -1px;

    in-out property <int> update-popup: 0;
    in-out property <length> popup-x-increment;
    in-out property <length> popup-y-increment;
    in-out property <length> popup-width-increment;
    in-out property <length> popup-height-increment;
}

export component TestCase {
    width: 600px;
    height: 400px;

    callback show_popup();
    show_popup => {
        popup.show();
    }

    // For manual testing
    TouchArea {
        clicked => {
            popup.show();
        }
    }

    // For manual testing set running to true
    Timer {
        running: false;
        interval: 1s;
        triggered => {
            Properties.popup-x-increment = 10px;
            Properties.popup-y-increment = 20px;
            Properties.popup-width-increment = 30px;
            Properties.popup-height-increment = 40px;
            Properties.update-popup += 1;
        }
    }

    Rectangle {
        background: red;
    }

    callback change-popup-properties(x-increment: length, y-increment: length, width-increment: length, height-increment: length);
    change-popup-properties(x-increment, y-increment, width-increment, height-increment) => {
        Properties.popup-x-increment = x-increment;
        Properties.popup-y-increment = y-increment;
        Properties.popup-width-increment = width-increment;
        Properties.popup-height-increment = height-increment;

        Properties.update-popup += 1;
    }

    popup := PopupWindow {
        x: 0;
        y: 0;
        width: 100px;
        height: 50px;

        in-out property <int> properties-changed <=> Properties.update-popup;

        changed properties-changed => {
            self.x += Properties.popup-x-increment;
            self.y += Properties.popup-y-increment;
            self.width += Properties.popup-width-increment;
            self.height += Properties.popup-height-increment;
        }

        changed width => {
            Properties.popup-width = self.width;
        }

        changed height => {
            Properties.popup-height = self.height;
        }

        changed x => {
            Properties.popup-x = self.x;
        }

        changed y => {
            Properties.popup-y = self.y;
        }

        close-policy: PopupClosePolicy.no-auto-close;

        init => {
            Properties.popup-initialized = true;
            Properties.popup-width = self.width;
            Properties.popup-height = self.height;
            Properties.popup-x = self.x;
            Properties.popup-y = self.y;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::*;

let instance = TestCase::new().unwrap();
let window = instance.window();
instance.window().set_size(slint::PhysicalSize::new(5000, 5000)); // Make the window large enough so we don't clip
let inner =  slint_testing::WindowInner::from_pub(&window);

assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), -1.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), false);

instance.invoke_show_popup();

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);
assert_eq!(instance.global::<Properties<'_>>().get_popup_x(), 0.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_y(), 0.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 100.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), 50.);

slint_testing::mock_elapsed_time(500);

for i in 1..11 {
    instance.invoke_change_popup_properties(10., 20., 30., 40.);
    slint_testing::mock_elapsed_time(500); // First triggers the Property Tracker
    slint_testing::mock_elapsed_time(500); // Second updates the popup properties, because the first just sets up the timer in single_shot
    assert_eq!(instance.global::<Properties<'_>>().get_popup_x(), i as f32 * 10., "Iteration: {}", i);
    assert_eq!(instance.global::<Properties<'_>>().get_popup_y(), i as f32 * 20., "Iteration: {}", i);

    assert_eq!(inner.active_popups().len(), 1);
    let popups = inner.active_popups();
    if let slint_testing::PopupWindowLocation::ChildWindow(position) = popups.first().unwrap().location {
        assert_eq!(position, slint_testing::LogicalPoint::new(i as f32 * 10., i as f32 * 20.))
    } else {
        assert!(false);
    }
}


Ok(())
}
}
// tests/cases/popups/popupwindow_size_fixed_layout .slint
mod popups_popupwindow_size_fixed_layout_ {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Check that buttons size adapt to the new window size

import { Button, VerticalBox, HorizontalBox } from "std-widgets.slint";

export global Properties {
    in-out property <bool> popup-initialized: false;
    in-out property <length> popup-width: -1px;
    in-out property <length> popup-height: -1px;

    in-out property <bool> button-in-popup-pressed: false;
    in-out property <bool> button-top-visible: false;

    in-out property <length> button-width: -1px;
    in-out property <length> button-height: -1px;
}

export component TestCase {
    in-out property <bool> show-buttons;

    callback show_popup();
    show_popup => {
        popup.show();
    }

    width: 600px;
    height: 400px;

    popup := PopupWindow {
        width: 600px;
        height: 300px;
        changed width => {
            Properties.popup-width = self.width;
        }

        changed height => {
            Properties.popup-height = self.height;
        }

        close-policy: PopupClosePolicy.no-auto-close;

        init => {
            Properties.popup-initialized = true;
            Properties.popup-width = self.width;
            Properties.popup-height = self.height;
        }

        VerticalLayout {
            if root.show-buttons: HorizontalLayout {
                Button {
                    text: "Button top";
                    init => {
                        Properties.button_top_visible = true;
                    }
                }

                Button {
                    text: "Button top";
                }

                Button {
                    text: "Button bottom";
                }
            }

            HorizontalLayout {
                Button {
                    text: root.show-buttons ? "Hide Buttons" : "Show buttons";

                    init => {
                        Properties.button-height = self.height;
                        Properties.button-width = self.width;
                    }

                    changed height => {
                        Properties.button-height = self.height;
                    }

                    changed width => {
                        Properties.button-width = self.width;
                    }

                    clicked => {
                        debug(self.text);
                        Properties.button-in-popup-pressed = true;
                        root.show-buttons = true;
                    }
                }

                if root.show-buttons: Rectangle {
                    width: 100px;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::*;

let instance = TestCase::new().unwrap();
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), -1.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), false);
assert_eq!(instance.global::<Properties<'_>>().get_button_top_visible(), false);

instance.invoke_show_popup();

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_top_visible(), false);

let popup_width = 600.;
let popup_height = 300.;

assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), popup_width);
assert_eq!(instance.global::<Properties<'_>>().get_button_width(), popup_width);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), popup_height);
assert_eq!(instance.global::<Properties<'_>>().get_button_height(), popup_height);


let window = instance.window();
let pressed_position = LogicalPosition::new(50., 40.);
window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left });
window.dispatch_event(platform::WindowEvent::PointerReleased { position: pressed_position, button: platform::PointerEventButton::Left });

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_in_popup_pressed(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_top_visible(), true);

window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left }); // To trigger recalculation
slint_testing::mock_elapsed_time(500);

assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), popup_height);
assert_eq!(instance.global::<Properties<'_>>().get_button_height(), popup_height / 2., "We have a button + a horizontal layout with buttons, they share equally the complete height");

assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), popup_width);
assert_eq!(instance.global::<Properties<'_>>().get_button_width(), popup_width - 100.);


Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::*;
use i_slint_core::platform::WindowEventDispatchResult::*;

let instance = TestCase::new().unwrap();
let window = instance.window();

// Base window has no interactive content
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerPressed { position: LogicalPosition::new(0., 0.), button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Rejected);
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerReleased { position: LogicalPosition::new(0., 0.), button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Rejected);

// The popup button fills the full area while show-buttons is false
instance.invoke_show_popup();
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerPressed { position: LogicalPosition::new(50., 40.), button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Accepted);
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerReleased { position: LogicalPosition::new(50., 40.), button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Accepted);

// Clicking below the popup, should be ignored
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerPressed { position: LogicalPosition::new(300., 350.), button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Rejected);

Ok(())
}
}
// tests/cases/popups/tooltip_conditional.slint
mod popups_tooltip_conditional {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// `if <cond>: Tooltip { ... }` gates the synthesized TooltipArea on the
// condition: when the condition is false the tooltip does not show on hover.

export component TestCase {
    width: 200px;
    height: 100px;

    in-out property <bool> tooltip-enabled: false;
    in-out property <int> init-count;

    TouchArea {
        if root.tooltip-enabled: Tooltip {
            Rectangle {
                init => { root.init-count += 1; }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
let inner = slint_testing::WindowInner::from_pub(&instance.window());

// Disabled: hovering and waiting past the show delay does not show the tooltip.
assert_eq!(instance.get_init_count(), 0);
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(100.0, 50.0),
});
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_init_count(), 0);
assert_eq!(inner.active_popups().len(), 0);

// Move the pointer away so re-entering re-arms the hover timer.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(-10.0, -10.0),
});
slint_testing::mock_elapsed_time(2000);

// Enable and hover again: the tooltip now shows after the delay.
instance.set_tooltip_enabled(true);
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(100.0, 50.0),
});
assert_eq!(instance.get_init_count(), 0);
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_init_count(), 1);
assert_eq!(inner.active_popups().len(), 1);

// Disable again while the popup is open: the next layout drops the
// conditional sub-component instance, and `unregister_item_tree` closes the
// popup because its `parent_item` no longer upgrades.
instance.set_tooltip_enabled(false);
slint_testing::mock_elapsed_time(1);
assert_eq!(inner.active_popups().len(), 0);

// Move away then back: hover no longer triggers the tooltip.
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(-10.0, -10.0),
});
slint_testing::mock_elapsed_time(2000);
instance.window().dispatch_event(WindowEvent::PointerMoved {
    position: LogicalPosition::new(100.0, 50.0),
});
slint_testing::mock_elapsed_time(600);
assert_eq!(instance.get_init_count(), 1);
assert_eq!(inner.active_popups().len(), 0);

Ok(())
}
}
// tests/cases/widgets/tableview.slint
mod widgets_tableview {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { StandardTableView } from "std-widgets.slint";

export component TestCase inherits Rectangle {
    callback set-current-row(int);

    out property <int> row-count: list.rows.length;
    out property <int> callback-current-row: -1;

    in-out property<[[StandardListViewItem]]> rows: [
        [{ text: "Item 1" }, { text: "Description"} ],
        [{ text: "Item 1" }, { text: "Description"}],
        [{ text: "Item 1" }, { text: "Description"}],
    ];
    in-out property <int> current-row <=> list.current-row;

    list := StandardTableView {
        rows: rows;

        columns: [
           { title: "Items" },
           { title: "Descriptions" },
        ];

        current-row-changed(index) => {
            callback-current-row = index;
        }
    }

    set-current-row(index) => {
        list.set-current-row(index);
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_row_count(), 3);
assert_eq!(instance.get_current_row(), -1);

assert_eq!(instance.get_callback_current_row(), -1);
instance.invoke_set_current_row(1);
assert_eq!(instance.get_callback_current_row(), 1);
assert_eq!(instance.get_current_row(), 1);

Ok(())
}
}
