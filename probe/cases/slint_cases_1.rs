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
// tests/cases/callbacks/callback_change_reevaluation.slint
mod callbacks_callback_change_reevaluation {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test that setting a callback handler from native code triggers
// re-evaluation of properties that depend on that callback's return value.
// Regression test for https://github.com/slint-ui/slint/issues/11673
// and https://github.com/slint-ui/slint/issues/9551

export global Logic {
    pure callback should-show() -> bool;
    pure callback compute-value() -> int;
}

export component TestCase inherits Window {
    width: 100phx;
    height: 100phx;

    // --- Global callback tests ---
    out property <bool> show-it: Logic.should-show();
    out property <int> out-value: Logic.compute-value();

    // Test from #11673: conditional element whose visibility depends on a callback
    if show-it: Rectangle {
        width: 100phx;
        height: 100phx;
        background: red;
        TouchArea {
            width: 100%;
            height: 100%;
            clicked => { click-count += 1; }
        }
    }
    in-out property <int> click-count: 0;

    // --- Root-level callback tests ---
    pure callback root-flag() -> bool;
    pure callback root-compute(int) -> int;

    out property <bool> root-flag-value: root.root-flag();
    out property <int> root-computed: root.root-compute(7);

    out property <bool> test: !show-it && out-value == 0 && !root-flag-value && root-computed == 0;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// --- Global callbacks ---
assert_eq!(instance.get_show_it(), false);
assert_eq!(instance.get_out_value(), 0);

instance.global::<Logic<'_>>().on_should_show(|| true);
assert_eq!(instance.get_show_it(), true);

instance.global::<Logic<'_>>().on_compute_value(|| 42);
assert_eq!(instance.get_out_value(), 42);

slint_testing::send_mouse_click(&instance, 50., 50.);
assert_eq!(instance.get_click_count(), 1);

instance.global::<Logic<'_>>().on_should_show(|| false);
assert_eq!(instance.get_show_it(), false);

instance.global::<Logic<'_>>().on_compute_value(|| 100);
assert_eq!(instance.get_out_value(), 100);

slint_testing::send_mouse_click(&instance, 50., 50.);
assert_eq!(instance.get_click_count(), 1);

// --- Root-level callbacks ---
assert_eq!(instance.get_root_flag_value(), false);
assert_eq!(instance.get_root_computed(), 0);

instance.on_root_flag(|| true);
assert_eq!(instance.get_root_flag_value(), true);

instance.on_root_compute(|x| x * 3);
assert_eq!(instance.get_root_computed(), 21);

instance.on_root_flag(|| false);
assert_eq!(instance.get_root_flag_value(), false);

instance.on_root_compute(|x| x + 1);
assert_eq!(instance.get_root_computed(), 8);

Ok(())
}
}
// tests/cases/callbacks/init_popup.slint
mod callbacks_init_popup {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Verify that the init callback is invoked in the correct order

export component TestCase inherits Rectangle {
    width: 300phx;
    height: 300phx;

    out property <int> popup-created;

    popup := PopupWindow {
        init => {
            popup-created += 1;
        }
    }

    TouchArea {
        clicked => {
            popup.show();
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_popup_created(), 1);

Ok(())
}
}
// tests/cases/crashes/issue_12203_add_model_item_in_pointer_event.slint
mod crashes_issue_12203_add_model_item_in_pointer_event {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Adding rows to the model from a pointer-event handler used to panic with
// "assertion failed: result.len() >= total_repeated_cells * 2" while the layout
// cache was recomputed mid-event, before the new rows were instantiated.

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    in-out property <[int]> items;
    out property <int> count: items.length;
    callback expand();

    Flickable {
        content-height: items.length * 30px;
        VerticalLayout {
            alignment: start;
            for item[index] in items: TouchArea {
                height: 30px;
                pointer-event(event) => {
                    if (event.button == PointerEventButton.left) && (event.kind == PointerEventKind.down) {
                        expand();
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
let model = std::rc::Rc::new(slint::VecModel::<i32>::from(vec![0]));
instance.set_items(model.clone().into());
instance.on_expand(move || {
    model.push(0);
    model.push(0);
});
slint_testing::send_mouse_click(&instance, 150., 15.);
assert_eq!(instance.get_count(), 3);

Ok(())
}
}
// tests/cases/elements/deprecated_rotation-origin.slint
mod elements_deprecated_rotation_origin {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase  {

    width: 800px;
    height: 600px;

    in-out property <string> result;

    a := Image {
        x: 100phx;
        y: 20phx;
        width: 20phx;
        height: 20phx;
        rotation-angle: 45deg;
        rotation-origin-x: 0phx;
        rotation-origin-y: self.height;
        TouchArea {
            clicked => {
                result += "A";
            }
        }
        Rectangle { background: red; }
    }

    b := Image {
        x: 100px;
        y: 120px;
        width: 50px;
        height: 3px;
        rotation-angle: 90deg;
        Rectangle { background: blue; }
        TouchArea {
            clicked => {
                result += "B";
            }
        }
    }

    init => {
        b.rotation-origin-y = 0px;
    }

    out property <bool> test:
        a.rotation-origin-x == 0px && a.rotation-origin-y == 20px &&
        b.rotation-origin-x == 25px && b.rotation-origin-y == 0px &&
        a.transform-origin.x == 0px && a.transform-origin.y == 20px &&
        b.transform-origin.x == 25px && b.transform-origin.y == 0px;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

slint_testing::send_mouse_click(&instance, 100.0, 38.0);
assert_eq!(instance.get_result(), "");
slint_testing::send_mouse_click(&instance, 101.0, 40.0);
assert_eq!(instance.get_result(), "A");
instance.set_result("".into());

slint_testing::send_mouse_click(&instance, 100.0 + 20.0, 120.0 + 1.0);
assert_eq!(instance.get_result(), "");
slint_testing::send_mouse_click(&instance, 125.0, 120.0 - 20.0);
assert_eq!(instance.get_result(), "B");
instance.set_result("".into());

Ok(())
}
}
// tests/cases/elements/flickable-ensure-visible.slint
mod elements_flickable_ensure_visible {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button } from "std-widgets.slint";
export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;
    no-frame: false;

    callback ensure_visible_(int, ScrollBehavior);
    ensure_visible_(rectangle_index, mode) => {
        if rectangle-index == 0 {
            r1.ensure_visible(mode);
        } else if rectangle-index == 1 {
            r2.ensure_visible(mode);
        } else if rectangle-index == 2 {
            r3.ensure_visible(mode);
        }
    }

    VerticalLayout {
        Button {
            property <int> counter: 0;
            text: "Press";
            clicked => {
                root.ensure_visible_(counter, ScrollBehavior.instant);
                counter = mod(counter + 1, 3);
            }
        }

        f := Flickable {
            content_width: 1000phx;
            content_height: 1000phx;

            r1 := Rectangle {
                x: 0px;
                y: 0px;
                width: 100px;
                height: 100px;
                background: red;
            }

            r2 := Rectangle {
                x: 300px;
                y: 300px;
                width: 100px;
                height: 100px;
                background: blue;
            }

            r3 := Rectangle {
                x: 700px;
                y: 700px;
                width: 100px;
                height: 100px;
                background: green;
            }
        }
    }

    in-out property <length> offset_x: -f.content_x;
    in-out property <length> offset_y: -f.content_y;
    out property <length> flickable_width: f.width;
    out property <length> flickable_height: f.height;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::LogicalPosition;

let instance = TestCase::new().unwrap();

const POS_RED_RECTANGLE: LogicalPosition = LogicalPosition::new(0., 0.);
const POS_GREEN_RECTANGLE: LogicalPosition = LogicalPosition::new(700., 700.);
const GREEN_RECTANGLE_WIDTH: f32 = 100.;
const GREEN_RECTANGLE_HEIGHT: f32 = 100.;
const SCROLL_BEHAVIOR: ScrollBehavior = ScrollBehavior::Instant;
const RED_RECTANGLE_INDEX: i32 = 0;
const BLUE_RECTANGLE_INDEX: i32 = 1;
const GREEN_RECTANGLE_INDEX: i32 = 2;


instance.invoke_ensure_visible_(RED_RECTANGLE_INDEX, SCROLL_BEHAVIOR);

assert_eq!(instance.get_offset_x(), 0., "The flickable does not scroll because the red rectangle is already in view");
assert_eq!(instance.get_offset_y(), 0., "The flickable does not scroll because the red rectangle is already in view");

instance.invoke_ensure_visible_(BLUE_RECTANGLE_INDEX, SCROLL_BEHAVIOR);

assert_eq!(instance.get_offset_x(), 0., "The flickable does not scroll because the blue rectangle is already in view");
assert_eq!(instance.get_offset_y(), 0., "The flickable does not scroll because the blue rectangle is already in view");

instance.invoke_ensure_visible_(GREEN_RECTANGLE_INDEX, SCROLL_BEHAVIOR);

assert_eq!(instance.get_offset_x(), POS_GREEN_RECTANGLE.x + GREEN_RECTANGLE_WIDTH - instance.get_flickable_width(), "The flickable scrolls until the right edge of the green rectangle is in view");
assert_eq!(instance.get_offset_y(), POS_GREEN_RECTANGLE.y + GREEN_RECTANGLE_HEIGHT - instance.get_flickable_height(), "The flickable scrolls until the bottom edge of the green rectangle is in view");

instance.invoke_ensure_visible_(RED_RECTANGLE_INDEX, SCROLL_BEHAVIOR);

assert_eq!(instance.get_offset_x(), POS_RED_RECTANGLE.x, "The flickable scrolls until the left edge of the red rectangle is in view");
assert_eq!(instance.get_offset_y(), POS_RED_RECTANGLE.y, "The flickable scrolls until the top edge of the red rectangle is in view");

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::LogicalPosition;

let instance = TestCase::new().unwrap();

const POS_RED_RECTANGLE: LogicalPosition = LogicalPosition::new(0., 0.);
const POS_GREEN_RECTANGLE: LogicalPosition = LogicalPosition::new(700., 700.);
const GREEN_RECTANGLE_WIDTH: f32 = 100.;
const GREEN_RECTANGLE_HEIGHT: f32 = 100.;
const SCROLL_BEHAVIOR: ScrollBehavior = ScrollBehavior::Smooth;
const RED_RECTANGLE_INDEX: i32 = 0;
const BLUE_RECTANGLE_INDEX: i32 = 1;
const GREEN_RECTANGLE_INDEX: i32 = 2;


instance.invoke_ensure_visible_(RED_RECTANGLE_INDEX, SCROLL_BEHAVIOR);

assert_eq!(instance.get_offset_x(), 0., "The flickable does not scroll because the red rectangle is already in view");
assert_eq!(instance.get_offset_y(), 0., "The flickable does not scroll because the red rectangle is already in view");

instance.invoke_ensure_visible_(BLUE_RECTANGLE_INDEX, SCROLL_BEHAVIOR);

assert_eq!(instance.get_offset_x(), 0., "The flickable does not scroll because the blue rectangle is already in view");
assert_eq!(instance.get_offset_y(), 0., "The flickable does not scroll because the blue rectangle is already in view");

instance.invoke_ensure_visible_(GREEN_RECTANGLE_INDEX, SCROLL_BEHAVIOR);
assert_eq!(instance.get_offset_x(), 0., "The flickable did not scroll yet");
assert_eq!(instance.get_offset_y(), 0., "The flickable did not scroll yet");
slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), POS_GREEN_RECTANGLE.x + GREEN_RECTANGLE_WIDTH - instance.get_flickable_width(), "The flickable scrolls until the right edge of the green rectangle is in view");
assert_eq!(instance.get_offset_y(), POS_GREEN_RECTANGLE.y + GREEN_RECTANGLE_HEIGHT - instance.get_flickable_height(), "The flickable scrolls until the bottom edge of the green rectangle is in view");


let offset_x = instance.get_offset_x();
let offset_y = instance.get_offset_y();
instance.invoke_ensure_visible_(RED_RECTANGLE_INDEX, SCROLL_BEHAVIOR);
assert_eq!(instance.get_offset_x(), offset_x, "The flickable did not scroll yet");
assert_eq!(instance.get_offset_y(), offset_y, "The flickable did not scroll yet");
slint_testing::mock_elapsed_time(1000000);
assert_eq!(instance.get_offset_x(), POS_RED_RECTANGLE.x, "The flickable scrolls until the left edge of the red rectangle is in view");
assert_eq!(instance.get_offset_y(), POS_RED_RECTANGLE.y, "The flickable scrolls until the top edge of the red rectangle is in view");

Ok(())
}
}
// tests/cases/elements/flickable_button_click.slint
mod elements_flickable_button_click {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// If we click on an element in the flickable and move the mouse we don't want to flick

import { Button } from "std-widgets.slint";
export component TestCase inherits Window {
    width: 500px;
    height: 500px;

    flick := Flickable {
        x: 0px;
        y: 0px;
        width: parent.width;
        height: parent.height;
        VerticalLayout {
            for i in 100: Button {
                property <int> index: i;
                text: "Button " + i;
                clicked => {
                    root.button-clicked = self.index;
                    debug("Button " + self.index + " clicked");
                }
            }
        }
    }

    out property <length> content_y <=> flick.content_y;
    out property <length> content_height <=> flick.content_height;
    out property <length> height_ <=> flick.height;
    out property <int> button-clicked: -1;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Test that mouse exit events are dispatched while scrolling
use slint::*;
let instance = TestCase::new().unwrap();
let window = instance.window();

assert!(instance.get_content_height() > instance.get_height_(), "{} > {} not fulfilled", instance.get_content_height(), instance.get_height_());

let pressed_position = LogicalPosition::new(250., 10.);
window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left });
window.dispatch_event(platform::WindowEvent::PointerReleased { position: pressed_position, button: platform::PointerEventButton::Left });

assert_eq!(instance.get_button_clicked(), 0);
assert_eq!(instance.get_content_y(), 0.);

let moved_position = LogicalPosition::new(250., 0.); // Moved cursor up
window.dispatch_event(platform::WindowEvent::PointerMoved { position: moved_position });

assert_eq!(instance.get_content_y(), 0.); // The flickable did not move

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::*;
use i_slint_core::platform::WindowEventDispatchResult::*;

let instance = TestCase::new().unwrap();
let window = instance.window();

let pressed_position = LogicalPosition::new(250., 10.);
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Accepted);
let res = window.dispatch_event_with_result(platform::WindowEvent::PointerReleased { position: pressed_position, button: platform::PointerEventButton::Left });
assert_eq!(res.unwrap(), Accepted);

let res = window.dispatch_event_with_result(platform::WindowEvent::PointerMoved { position: LogicalPosition::new(250., 0.) });
assert_eq!(res.unwrap(), Accepted);

let res = window.dispatch_event_with_result(platform::WindowEvent::PointerScrolled { position: LogicalPosition::new(250.0, 100.0), delta_x: 0.0, delta_y: -75.0 });
assert_eq!(res.unwrap(), Accepted);

Ok(())
}
}
// tests/cases/elements/flickable_click_passthrough_timing.slint
mod elements_flickable_click_passthrough_timing {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// #13118
export component TestCaseAfterHover inherits Window {
    width: 100px;
    height: 100px;

    TouchArea {
        clicked => { root.counter += 1; }

        Flickable {
            width: 100px;
            height: 100px;
            content-width: 100px;
            content-height: 200px;

            Rectangle {
                width: 100px;
                height: 200px;
                background: gray;
            }
        }
    }

    out property <int> counter: 0;
}

export component TestCaseDelayedStartDrag inherits Window {
    width: 100px;
    height: 100px;

    TouchArea {
        clicked => { root.counter += 1; }

        flick := Flickable {
            width: 100px;
            height: 100px;
            content-width: 100px;
            content-height: 200px;

            Rectangle {
                width: 100px;
                height: 200px;
                background: gray;
            }
        }
    }

    out property <int> counter: 0;
    out property <length> content-y: flick.content-y;
}

export component TestCaseSecondFinger inherits Window {
    width: 200px;
    height: 200px;

    TouchArea {
        clicked => { root.counter += 1; }

        Flickable {
            width: 200px;
            height: 200px;
            content-width: 300px;
            content-height: 300px;
        }
    }

    out property <int> counter: 0;
}

export component TestCaseSwipeGestureHandler inherits Window {
    width: 200px;
    height: 100px;

    TouchArea {
        x: 0;
        width: 100px;
        clicked => { root.counter += 1; }

        SwipeGestureHandler {
            width: 100px;
            height: 100px;
            handle-swipe-down: true;
        }
    }

    TouchArea {
        x: 100px;
        width: 100px;
        clicked => { root.sibling-counter += 1; }
    }
    SwipeGestureHandler {
        x: 100px;
        width: 100px;
        height: 100px;
        handle-swipe-down: true;
    }

    out property <int> counter: 0;
    out property <int> sibling-counter: 0;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseAfterHover::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 50.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseDelayedStartDrag::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(150);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 30.0) });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 10.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 10.0), button: PointerEventButton::Left });
assert_eq!(instance.get_content_y(), -40.);
assert_eq!(instance.get_counter(), 0);

Ok(())
}
#[test] fn t2() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint_testing::{InternalEvent, LogicalPoint, TouchPhase};
use slint::platform::WindowEvent;
let instance = TestCaseSecondFinger::new().unwrap();

instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 1, position: LogicalPoint::new(100.0, 100.0), phase: TouchPhase::Started, event_time: None, history: Default::default() }));
slint_testing::mock_elapsed_time(10);

instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 2, position: LogicalPoint::new(10.0, 10.0), phase: TouchPhase::Started, event_time: None, history: Default::default() }));
assert_eq!(instance.get_counter(), 0);

Ok(())
}
#[test] fn t3() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseSwipeGestureHandler::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 1);

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 53.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 53.0), button: PointerEventButton::Left });
assert_eq!(instance.get_counter(), 2);

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(150.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(150.0, 50.0), button: PointerEventButton::Left });
assert_eq!(instance.get_sibling_counter(), 0);

Ok(())
}
#[test] fn t4() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCaseDelayedStartDrag::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 47.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(50.0, 47.0), button: PointerEventButton::Left });
assert_eq!(instance.get_content_y(), 0.);
assert_eq!(instance.get_counter(), 1);

Ok(())
}
}
// tests/cases/elements/flickable_ensure_visible_nested.slint
mod elements_flickable_ensure_visible_nested {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 200phx;
    height: 200phx;

    public function reveal(behavior: ScrollBehavior) {
        target.ensure-visible(behavior);
    }

    outer := Flickable {
        content_width: 200phx;
        content_height: 1000phx;

        inner := Flickable {
            y: 100phx;
            width: 200phx;
            height: 200phx;
            content_width: 200phx;
            content_height: 2000phx;

            target := Rectangle {
                y: 1000phx;
                height: 50phx;
                background: green;
            }
        }
    }

    out property <length> outer_offset: -outer.content_y;
    out property <length> inner_offset: -inner.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
for behavior in [ScrollBehavior::Instant, ScrollBehavior::Smooth] {
    let instance = TestCase::new().unwrap();
    instance.invoke_reveal(behavior);
    slint_testing::mock_elapsed_time(5000);
    assert_eq!(instance.get_inner_offset(), 850., "{behavior:?}");
    assert_eq!(instance.get_outer_offset(), 100., "{behavior:?}");
}

Ok(())
}
}
// tests/cases/elements/flickable_off_axis_move.slint
mod elements_flickable_off_axis_move {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A drag that first moves along an axis the Flickable can't pan,
// and then along an axis it can pan, still pans the Flickable. #13673

export component TestCase inherits Window {
    width: 100px;
    height: 100px;

    TouchArea {
        clicked => { root.clicked-count += 1; }

        f := Flickable {
            width: 100px;
            height: 100px;
            content-width: parent.width; // Only vertical flick
            content-height: 200px;
        }
    }

    out property <length> content-x: f.content-x;
    out property <length> content-y: f.content-y;
    out property <int> clicked-count;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
// Past the dead zone horizontally, but the content is exactly as wide as the Flickable
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(62.0, 50.0) });
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), 0.);
// The vertical move pans the content
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(62.0, 10.0) });
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), -40.);
slint_testing::mock_elapsed_time(1000);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(62.0, 10.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_y(), -40.);
assert_eq!(instance.get_clicked_count(), 0, "The flickable flicked, so the TouchArea should not receive the event");

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};
let instance = TestCase::new().unwrap();

instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
// Past the dead zone horizontally, but the content is exactly as wide as the Flickable
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(62.0, 50.0) });
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), 0.);
// The vertical move pans the content
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(62.0, 10.0) });
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), -40.);
slint_testing::mock_elapsed_time(1000);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(62.0, 10.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_y(), -40.);
assert_eq!(instance.get_clicked_count(), 0, "The flickable flicked, so the TouchArea should not receive the event");

Ok(())
}
}
// tests/cases/elements/flickable_stay_in_bounds.slint
mod elements_flickable_stay_in_bounds {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


export component TestCase inherits Window {
    width: 500phx;
    height: 500phx;

    fli := Flickable {
        x: 50phx;
        y: 10phx;
        width: 250phx;
        height: 300phx;
        content-height: 800phx;
        content-width: 400phx;
    }

    in-out property fli_width <=> fli.width;
    in-out property fli_height <=> fli.height;
    in-out property fli_content_width <=> fli.content_width;
    in-out property fli_content_height <=> fli.content_height;
    in-out property fli_content_x <=> fli.content_x;
    in-out property fli_content_y <=> fli.content_y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert_eq!(instance.get_fli_width(), 250.0);
assert_eq!(instance.get_fli_height(), 300.0);
assert_eq!(instance.get_fli_content_width(), 400.0);
assert_eq!(instance.get_fli_content_height(), 800.0);
assert_eq!(instance.get_fli_content_x(), 0.0);
assert_eq!(instance.get_fli_content_y(), 0.0);

instance.set_fli_content_x(-100.0);
instance.set_fli_content_y(100.0);

assert_eq!(instance.get_fli_content_x(), -100.0);
assert_eq!(instance.get_fli_content_y(), 100.0);

slint_testing::mock_elapsed_time(1); // let change handler run

assert_eq!(instance.get_fli_content_x(), -100.0);
assert_eq!(instance.get_fli_content_y(), 0.0);

instance.set_fli_content_y(-200.0);
instance.set_fli_width(350.0);

slint_testing::mock_elapsed_time(1); // let change handler run
assert_eq!(instance.get_fli_content_y(), -200.0);
assert_eq!(instance.get_fli_content_x(), -50.0); // we must stay in bounds

instance.set_fli_content_height(315.0);
slint_testing::mock_elapsed_time(1);
assert_eq!(instance.get_fli_content_y(), -15.0);
assert_eq!(instance.get_fli_content_x(), -50.0);

Ok(())
}
}
// tests/cases/elements/listview.slint
mod elements_listview {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ListView  } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 400px;
    height: 540px;

    in-out property <string> value;
    out property listview-content-height <=> listview.content-height;
    out property listview-content-width <=> listview.content-width;
    out property listview-preferred-height <=> listview.preferred-height;

    out property <bool> test: true;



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
            background: @linear-gradient(90deg, data.bg,data.bg.brighter(0.5));
            HorizontalLayout {
                text_Name := Text {
                    height: 100px;
                    text: data.text;
                    color: data.color;
                    font_size: 20px ;
                    min-width: 1500px;
                }
            }
            TouchArea { clicked => { value = data.text; } }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
slint_testing::send_mouse_click(&instance, 5., 205.);
assert_eq!(instance.get_value(), "Green");
assert!(instance.get_test());
assert_eq!(instance.get_listview_content_height(), 8. * 100.);
assert_eq!(instance.get_listview_content_width(), 1500.);

// scroll all the way down with the mouse wheel and click on the last item
use slint::{LogicalPosition, platform::WindowEvent };
for _ in 0..10 {
    instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(25.0, 105.0), delta_x: 0.0, delta_y: -50.0 });
}
slint_testing::send_mouse_click(&instance, 5., 441.);
assert_eq!(instance.get_value(), "Cyan");


Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_reuses_instances.slint
mod elements_listview_ensure_row_visible_reuses_instances {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Rows 0 to 6 are visible, row 6 only partly.
// Scrolling to a row with an instance, or to the row next to them as an arrow key does,
// keeps the instances of the visible rows, so their state survives.
// It used to create all of them again.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300px;
    height: 650px;

    out property <length> content-y <=> listview.content-y;

    callback ensure-row-visible(int);
    ensure-row-visible(row) => {
        listview.ensure-row-visible(row, ScrollBehavior.instant);
    }

    callback row-initialized(int);

    listview := ListView {
        width: 300px;
        height: 650px;
        for i in 100: Rectangle {
            height: 100px;
            init => {
                row-initialized(i);
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};
use std::sync::Arc;
use core::cell::RefCell;

let instance = TestCase::new().unwrap();
let layout = || {
    instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(1., 1.) });
};
layout();

let v = Arc::new(RefCell::new(vec![]));
instance.on_row_initialized({
    let v = v.clone();
    move |row_index| {
        let v = v.clone();
        v.borrow_mut().push(row_index);
    }
});

instance.invoke_ensure_row_visible(6);
layout();
assert_eq!(instance.get_content_y(), -50.);
assert_eq!(v.borrow().len(), 0, "Row 6 is visible from the beginning");

// The next row has no instance yet: only it gets created.
instance.invoke_ensure_row_visible(7);
layout();
assert_eq!(instance.get_content_y(), -150.);
assert_eq!(*v.borrow(), vec![7], "Only row 7 gets newly instantiated");

v.borrow_mut().clear();

// Row 0 lost its instance when it scrolled out: only it gets created.
instance.invoke_ensure_row_visible(0);
layout();
assert_eq!(instance.get_content_y(), 0.);
assert_eq!(*v.borrow(), vec![0], "Only row 0 gets newly instantiated because it lost its instance when it went out of the viewport");

v.borrow_mut().clear();

// Random seek scroll up
instance.invoke_ensure_row_visible(57);
layout();
let mut created = v.borrow().clone();
created.sort();
assert_eq!(created, vec![51, 52, 53, 54, 55, 56, 57], "Row 57 is bottom aligned");

// Random seek scroll down
v.borrow_mut().clear();
instance.invoke_ensure_row_visible(20);
layout();
assert_eq!(instance.get_content_y(), -2000.);
let mut created = v.borrow().clone();
created.sort();
assert_eq!(created, vec![20, 21, 22, 23, 24, 25, 26], "Row 20 is top aligned");

Ok(())
}
}
// tests/cases/elements/listview_ensure_row_visible_smooth_pointer_over.slint
mod elements_listview_ensure_row_visible_smooth_pointer_over {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A smooth `ensure-row-visible` must keep scrolling while the pointer moves over the ListView.
// It used to stop when a pointer move laid out the ListView in a new tick before `content-y` was evaluated,
// because the scroll looked as if no binding drove it anymore.

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 600px;
    height: 600px;

    callback ensure-row-visible(int, ScrollBehavior);
    ensure-row-visible(row, behavior) => {
        listview.ensure-row-visible(row, behavior);
    }

    out property <length> content-y <=> listview.content-y;
    out property <length> visible-height <=> listview.visible-height;

    listview := ListView {
        for i in 1000: Rectangle {
            height: 50px;
        }
    }
}


}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::language::ScrollBehavior;
use slint::{platform::WindowEvent, LogicalPosition};

const ROW_HEIGHT: f32 = 50.;

let instance = TestCase::new().unwrap();
let viewport = instance.get_visible_height();

let target = -(901. * ROW_HEIGHT - viewport);
instance.invoke_ensure_row_visible(900, ScrollBehavior::Smooth);
slint_testing::mock_elapsed_time(5);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200., 300.) });
slint_testing::mock_elapsed_time(5);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(200., 320.) });
slint_testing::mock_elapsed_time(10000000);
assert_eq!(instance.get_content_y(), target);

Ok(())
}
}
// tests/cases/elements/listview_jump_keeps_offset.slint
mod elements_listview_jump_keeps_offset {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Setting viewport-y far from the current position keeps the offset into the row (#4463)

import { ListView } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 400px;
    height: 300px;

    in-out property <length> viewport-y <=> lv.viewport-y;
    out property <int> clicked-row: -1;
    out property <length> clicked-y;

    lv := ListView {
        for row[index] in 2: Rectangle {
            height: 800px;
            TouchArea {
                clicked => {
                    root.clicked-row = index;
                    root.clicked-y = self.mouse-y;
                }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

// Scroll to the end, so that only the second row is instantiated
instance.set_viewport_y(-1300.);
slint_testing::send_mouse_click(&instance, 50., 10.);
assert_eq!(instance.get_clicked_row(), 1);
assert_eq!(instance.get_clicked_y(), 510.);

instance.set_viewport_y(-200.);
slint_testing::send_mouse_click(&instance, 50., 10.);
assert_eq!(instance.get_viewport_y(), -200.);
assert_eq!(instance.get_clicked_row(), 0);
assert_eq!(instance.get_clicked_y(), 210.);

Ok(())
}
}
// tests/cases/elements/scaling2.slint
mod elements_scaling2 {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase  {
    width: 800px;
    height: 600px;

    in-out property <string> result;

    r-a := Rectangle {
        x: 10px;
        y: 10px;
        width: 20px;
        height: 20px;
        transform-origin: { x: 0px, y: 0px };
        transform-scale: 2;
        TouchArea {
            clicked => { result += "A"}
        }
    }


    r-b := Rectangle {
        x: 100px;
        y: 100px;
        width: 20px;
        height: 20px;
        transform-scale: 3;
        transform-scale-x: 0.5;
        TouchArea {
            clicked => { result += "B"}
        }
    }

    out property <bool> test:
        r-a.transform-scale == 2 && r-a.transform-scale-x == 2 && r-a.transform-scale-y == 2 &&
        r-b.transform-scale-x == 0.5 && r-b.transform-scale-y == 3;


}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_test(), true);

slint_testing::send_mouse_click(&instance, 10.0 + 39.0 , 10.0 + 39.0);
assert_eq!(instance.get_result(), "A", "was just clicked inside");
slint_testing::send_mouse_click(&instance, 10.0 + 19.0 , 10.0 + 41.0);
assert_eq!(instance.get_result(), "A", "was just clicked outside");
slint_testing::send_mouse_click(&instance, 10.0 + 41.0 , 10.0 + 19.0);
assert_eq!(instance.get_result(), "A", "was just clicked outside again");


slint_testing::send_mouse_click(&instance, 100.0 + 6. , 100.0 - 19.0);
assert_eq!(instance.get_result(), "AB", "was just clicked inside");
slint_testing::send_mouse_click(&instance, 100.0 + 4., 100.0);
assert_eq!(instance.get_result(), "AB", "was just clicked outside");
slint_testing::send_mouse_click(&instance, 100.0 + 10., 100. - 21.);
assert_eq!(instance.get_result(), "AB", "was just clicked outside again");

Ok(())
}
}
// tests/cases/elements/timer_restart_in_inlined_conditional.slint
mod elements_timer_restart_in_inlined_conditional {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A `restart()` on a timer that lives in an inlined component used from a
// conditional, which is itself inside another inlined component. Inlining
// duplicates the repeated sub-component and its timers, and the duplicated
// timer's element reference must be remapped, otherwise lowering the
// `restart()` call cannot find the timer.

export global G {
    in-out property <string> res;
}

component Overlay {
    width: 100%;
    height: 100%;

    t := Timer {
        interval: 100ms;
        running: false;
        triggered => {
            G.res += "t";
            self.stop();
        }
    }

    TouchArea {
        clicked => {
            t.restart();
        }
    }

    init => {
        t.start();
    }
}

component Middle {
    width: 100%;
    height: 100%;
    in property <bool> show-overlay;

    if show-overlay: Overlay { }
}

export component TestCase inherits Window {
    width: 100px;
    height: 100px;
    in-out property <string> result <=> G.res;

    Middle {
        width: 100%;
        height: 100%;
        show-overlay: true;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
// The timer started from `init` fires once.
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "t");
// Clicking restarts it, so it fires again.
slint_testing::send_mouse_click(&instance, 50., 50.);
slint_testing::mock_elapsed_time(1);
slint_testing::mock_elapsed_time(100);
assert_eq!(instance.get_result(), "tt");

Ok(())
}
}
// tests/cases/focus/focus-scrolled-out-of-flickable.slint
mod focus_focus_scrolled_out_of_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A focused item that a Flickable only scrolled out of view keeps the focus through pointer input.
// A key pressed while it's out of view reaches it too, and so does one after it's scrolled back.
// A LineEdit clips its own content, so the nearest clip around its text input isn't the Flickable's.
// Contrast text-input-focused-tabwidget.slint: an item hidden with `visible: false` loses the focus.

import { LineEdit } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 200px;
    height: 200px;

    out property <int> keys-heard;
    out property <bool> inner-has-focus: inner.has-focus;
    in-out property <length> scroll <=> flick.content-y;

    public function focus-inner() {
        inner.focus();
    }

    out property <bool> edit-has-focus: edit.has-focus;
    out property <string> edit-text: edit.text;

    public function focus-edit() {
        edit.focus();
    }

    FocusScope {
        key-pressed(event) => {
            root.keys-heard += 1;
            accept
        }

        flick := Flickable {
            x: 0px;
            y: 0px;
            width: 200px;
            height: 100px;
            content-height: 1000px;

            inner := FocusScope {
                x: 0px;
                y: 0px;
                width: 200px;
                height: 50px;
            }

            edit := LineEdit {
                x: 0px;
                y: 55px;
                width: 200px;
                height: 40px;
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
instance.invoke_focus_inner();
assert!(instance.get_inner_has_focus());

// The pointer moves while the Flickable has scrolled the focused item out of view.
instance.set_scroll(-500.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100., 150.) });
assert!(instance.get_inner_has_focus());

// A key while it's out of view reaches it and bubbles up.
slint_testing::send_keyboard_string_sequence(&instance, "a");
assert!(instance.get_inner_has_focus());
assert_eq!(instance.get_keys_heard(), 1);

// The wheel scrolls it back, and the next key reaches it too.
for _ in 0..5 {
    instance.window().dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(100., 50.),
        delta_x: 0.,
        delta_y: 100.,
    });
}
assert_eq!(instance.get_scroll(), 0.);
assert!(instance.get_inner_has_focus());
slint_testing::send_keyboard_string_sequence(&instance, "b");
assert_eq!(instance.get_keys_heard(), 2);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
instance.invoke_focus_edit();
assert!(instance.get_edit_has_focus());

instance.set_scroll(-500.);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100., 150.) });
assert!(instance.get_edit_has_focus());

slint_testing::send_keyboard_string_sequence(&instance, "a");
assert!(instance.get_edit_has_focus());
assert_eq!(instance.get_edit_text(), "a");

instance.set_scroll(0.);
slint_testing::send_keyboard_string_sequence(&instance, "b");
assert_eq!(instance.get_edit_text(), "ab");

Ok(())
}
}
// tests/cases/focus/listview-hidden.slint
mod focus_listview_hidden {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Issue #7341
// Check that changing focus while the current item is hidden does not panic

import { LineEdit, StandardListView } from "std-widgets.slint";
export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    forward-focus: l1;
    out property l1-has-focus <=> l1.has-focus;
    out property l2-has-focus <=> l2.has-focus;
    out property lv-has-focus <=> lv.has-focus;
    out property current-item <=> lv.current-item;
    out property content-y <=> lv.content-y;
    out property <length> item-height: lv.content-height / lv.model.length;


    VerticalLayout {
        l1 := LineEdit {}
        lv := StandardListView {
            model: [ { text: "a"}, { text: "b"}, { text: "c"}, { text: "d"}, { text: "e"}, { text: "f"}, { text: "g"}, { text: "h"}, { text: "i"}, { text: "j"}, { text: "k"}, { text: "l"}, { text: "m"}, { text: "n"}, { text: "o"}, { text: "p"}, { text: "q"}, { text: "r"}, { text: "s"}, { text: "t"}, { text: "u"}, { text: "v"}, { text: "w"}, { text: "x"}, { text: "y"}, { text: "z"} ];
           current-item-changed(current-item) => {
               debug("current-item-changed", current-item);
           }
        }
        l2 := LineEdit {}
    }

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{LogicalPosition, SharedString};
use slint::platform::{Key, WindowEvent};
let instance = TestCase::new().unwrap();
assert!(instance.get_l1_has_focus());
assert!(!instance.get_lv_has_focus());
assert!(!instance.get_l2_has_focus());
assert_eq!(instance.get_current_item(), -1);
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(!instance.get_l1_has_focus());
assert!(instance.get_lv_has_focus());
assert!(!instance.get_l2_has_focus());
assert_eq!(instance.get_current_item(), 0);
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::DownArrow));
assert_eq!(instance.get_current_item(), 1);

slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(!instance.get_l1_has_focus());
assert!(!instance.get_lv_has_focus());
assert!(instance.get_l2_has_focus());
assert_eq!(instance.get_current_item(), 1);

let delta_y = -600.0;

assert_eq!(instance.get_content_y(), 0.0);
instance.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(150.0, 150.0), delta_x: -0.0, delta_y });
assert_eq!(instance.get_content_y(), delta_y);
assert_eq!(instance.get_current_item(), 1);
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::Backtab));
assert!(!instance.get_l1_has_focus());
assert!(instance.get_lv_has_focus());
assert!(!instance.get_l2_has_focus());
assert_eq!(instance.get_current_item(), 1);
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::Backtab));
assert!(instance.get_l1_has_focus());
assert!(!instance.get_lv_has_focus());
assert!(!instance.get_l2_has_focus());
assert_eq!(instance.get_current_item(), 1);
slint_testing::send_keyboard_string_sequence(&instance, "\t");
assert!(!instance.get_l1_has_focus());
assert!(instance.get_lv_has_focus());
assert!(!instance.get_l2_has_focus());
assert_eq!(instance.get_current_item(), 1);

slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::UpArrow));
let mut x = (-delta_y / instance.get_item_height()).round() as i32 - 1;
assert_eq!(instance.get_current_item(), x);
while x > 0 {
    slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::UpArrow));
    x -= 1;
    assert_eq!(instance.get_current_item(), x);
}
slint_testing::send_keyboard_string_sequence(&instance, &SharedString::from(Key::UpArrow));
assert_eq!(instance.get_current_item(), 0);

Ok(())
}
}
// tests/cases/focus/tab-into-line-edit-scrolled-out-of-flickable.slint
mod focus_tab_into_line_edit_scrolled_out_of_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Tab reaches a LineEdit that a Flickable scrolled out of view, like the FocusScopes in issue_10321_tab_focus_flickable.slint.
// A LineEdit clips its own content, so the nearest clip around its text input isn't the Flickable's.

import { LineEdit } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 200px;
    height: 110px;

    out property <int> focused-index: -1;

    Flickable {
        width: 100%;
        height: 100%;
        content-height: 420px;

        VerticalLayout {
            width: parent.width;
            spacing: 10px;

            for _[index] in 6: LineEdit {
                height: 60px;
                changed has-focus => {
                    if self.has-focus {
                        root.focused-index = index;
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
assert_eq!(instance.get_focused_index(), -1);

for i in 0..=5 {
    slint_testing::send_keyboard_string_sequence(&instance, "\t");
    assert_eq!(instance.get_focused_index(), i, "tab to line edit {i}");
}

Ok(())
}
}
// tests/cases/focus/text-input-focused-tabwidget.slint
mod focus_text_input_focused_tabwidget {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Switching a TabWidget away from a tab that holds the focused LineEdit must
// drop the input focus, so that `TextInputInterface.text-input-focused` becomes
// false and the platform tears the input method down (hides the virtual
// keyboard and, on Android, the native text-selection/caret handle popups).
//
//   The Android selection/caret handles are native PopupWindows tied to the
//   focused TextInput. They are dismissed via:
//       FocusOut -> set_text_input_focused(false)
//                -> InputMethodRequest::Disable
//                -> show_or_hide_soft_input(false)
//                -> Java hide_keyboard() -> setCursorPos(..., 0)   (hides handles)
//   So they only go away when the TextInput loses focus.
//
//   A TabWidget switch does NOT cause a FocusOut. lower_tabwidget.rs gives
//   each Tab's content a `visible: <current-index == n>` binding (it explicitly
//   forbids the user setting `visible` on a Tab), so the non-current tab's
//   LineEdit is merely hidden — the element stays alive and keeps the focus.
//
//   Slint resets focus held by an invisible item lazily, when the next input
//   event arrives. The key-event handler did this already; a tab is switched
//   with a pointer tap, not a key press, so WindowInner::process_mouse_input()
//   now performs the same check (see window.rs).
//
//   Contrast text-input-focused-condition-disable.slint: there the LineEdit
//   lives under an `if`, so disabling the condition *destroys* the element, and
//   destruction releases its focus. A TabWidget keeps the element.

import { LineEdit, TabWidget } from "std-widgets.slint";

export component TestCase inherits Window {
    width: 300px;
    height: 300px;

    in-out property <int> current-tab: 0;

    callback focus-the-line-edit();
    focus-the-line-edit => {
        le.focus();
    }

    TabWidget {
        current-index <=> root.current-tab;
        Tab {
            title: "One";
            le := LineEdit { }
        }
        Tab {
            title: "Two";
            Rectangle { }
        }
    }

    out property <bool> le-has-focus <=> le.has-focus;
    out property <bool> focused: TextInputInterface.text-input-focused;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition};

let instance = TestCase::new().unwrap();
// A pointer event makes the runtime traverse the item tree (as in the other
// text-input-focused tests).
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(0., 0.) });
assert!(!instance.get_focused());

instance.invoke_focus_the_line_edit();
assert!(instance.get_le_has_focus());
assert!(instance.get_focused());

// Switch to the second tab: the first tab (and its LineEdit) becomes invisible,
// but the element is not destroyed.
instance.set_current_tab(1);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(0., 0.) });

// The LineEdit is no longer visible, so it must no longer hold the input focus.
assert!(!instance.get_focused());

Ok(())
}
}
// tests/cases/input/swipegesturehandler.slint
mod input_swipegesturehandler {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


export component TestCase inherits Window {
    width: 600px;
    height: 600px;

    in-out property <string> r;
    in property <bool> enabled <=> right-gesture.enabled;
    out property ta_hover <=> ta.has-hover;
    out property ta_pressed <=> ta.pressed;
    out property down-swiping <=> down-gesture.swiping;
    out property left-swiping <=> left-gesture.swiping;
    out property right-swiping <=> right-gesture.swiping;

    function distance(a: Point, b: Point) -> float {
        return sqrt((a.x / 1px - b.x / 1px).pow(2) + (a.y / 1px - b.y / 1px).pow(2));
    }
    public function invoke_cancel() {
        left-gesture.cancel()
    }

    down-gesture := SwipeGestureHandler {
        handle-swipe-down: true;
        handle-swipe-left: false;
        swiped => {
            r += "S1(" + distance(self.current-position, self.pressed-position) + ")";
        }
        cancelled => {
            r += "C1(" + distance(self.current-position, self.pressed-position) + ")";
        }
        VerticalLayout {
            left-gesture := SwipeGestureHandler {
                handle-swipe-left: true;
                swiped => {
                    r += "S2(" + distance(self.current-position, self.pressed-position) + ")";
                }
                moved => {
                    r += "M2(" + distance(self.current-position, self.pressed-position) + ")";
                }
                cancelled => {
                    r += "C2(" + distance(self.current-position, self.pressed-position) + ")";
                }
            }

            right-gesture := SwipeGestureHandler {
                handle-swipe-right: true;
                ta := TouchArea {
                    clicked => {
                        r += "clicked()"
                    }
                }

                swiped => {
                    r += "S3(" + distance(self.current-position, self.pressed-position) + ")";
                }
            }
        }
    }

    init => {
        // Just make sure it doesn't crash the interpreter
        left-gesture.cancel();
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_enabled(), true);
assert_eq!(instance.get_r(), "");
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);

use slint::{platform::WindowEvent, LogicalPosition, platform::PointerEventButton};

// click
slint_testing::send_mouse_click(&instance, 500., 500.);
assert_eq!(instance.get_r(), "clicked()");
assert_eq!(instance.get_ta_hover(), true);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
instance.set_r("".into());


// Down
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(4.0, 4.0) });
assert_eq!(instance.get_ta_hover(), false);
slint_testing::mock_elapsed_time(20);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(300.0, 400.0) });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(300.0, 400.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(20);
assert_eq!(instance.get_ta_pressed(), false); // because we might recognize it as a gesture
assert_eq!(instance.get_ta_hover(), true, "must be hover");
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(299.0, 402.0) });
slint_testing::mock_elapsed_time(20);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_ta_hover(), true);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(298.0, 452.0) });
slint_testing::mock_elapsed_time(20);
assert_eq!(instance.get_ta_pressed(), false);
// The down-gesture owns the pan. `ta` is outside the dispatch path and loses hover.
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), true);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
slint_testing::mock_elapsed_time(220);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(350.0, 482.0) });
slint_testing::mock_elapsed_time(20);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), true);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_r(), "");

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(316.0, 463.0) });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(316.0, 463.0), button: PointerEventButton::Left });
assert_eq!(instance.get_r(), "S1(65)");
assert_eq!(instance.get_ta_pressed(), false);
// Releasing the grab ends the gesture and synthesizes a Moved at the release position.
// The pointer is over `ta`, so hover becomes true.
assert_eq!(instance.get_ta_hover(), true);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
instance.set_r("".into());

// Left
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
slint_testing::mock_elapsed_time(20);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(20);
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_r(), "");
slint_testing::mock_elapsed_time(20);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(80.0, 100.0) });
slint_testing::mock_elapsed_time(80);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(65.0, 112.0) });
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_left_swiping(), true);
assert_eq!(instance.get_r(), "M2(37)");
instance.window().dispatch_event(WindowEvent::PointerExited);
assert_eq!(instance.get_r(), "M2(37)C2(37)");
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_ta_hover(), false);


// Left again but cancel in the middle
instance.set_r("".into());
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 100.0) });
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
slint_testing::mock_elapsed_time(20);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(120);
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_r(), "");
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(80.0, 100.0) });
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_left_swiping(), true);
assert_eq!(instance.get_r(), "M2(20)");
instance.invoke_invoke_cancel();
assert_eq!(instance.get_r(), "M2(20)C2(20)");
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_ta_hover(), false);
slint_testing::mock_elapsed_time(120);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(60.0, 100.0) });
slint_testing::mock_elapsed_time(120);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(100.0, 100.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(120);
assert_eq!(instance.get_r(), "M2(20)C2(20)");
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);
assert_eq!(instance.get_ta_hover(), false);

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, LogicalPosition, platform::PointerEventButton};

// swipe two swipe area at the same time
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_enabled(), true);
assert_eq!(instance.get_r(), "");
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);

instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(100.0, 400.0) });
assert_eq!(instance.get_ta_hover(), true);
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(100.0, 400.0), button: PointerEventButton::Left });
assert_eq!(instance.get_ta_hover(), true);
assert_eq!(instance.get_ta_pressed(), false);
// wait a very long time
slint_testing::mock_elapsed_time(1300);
assert_eq!(instance.get_ta_hover(), true);
assert_eq!(instance.get_ta_pressed(), true);
// up right
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(130.0, 380.0) });
assert_eq!(instance.get_r(), "");
assert_eq!(instance.get_ta_hover(), false, "hover was cancelled");
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), true);
// now down right: this cancel the previous swipe
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(110.0, 519.0) });
assert_eq!(instance.get_r(), "");
assert_eq!(instance.get_ta_hover(), false);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_down_swiping(), true);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false, "got cancelled");

instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(220.0, 519.0), button: PointerEventButton::Left });
assert_eq!(instance.get_r(), "S1(169)");
assert_eq!(instance.get_ta_hover(), true);
assert_eq!(instance.get_ta_pressed(), false);
assert_eq!(instance.get_down_swiping(), false);
assert_eq!(instance.get_left_swiping(), false);
assert_eq!(instance.get_right_swiping(), false);

Ok(())
}
}
// tests/cases/input/toucharea_disable_on_press.slint
mod input_toucharea_disable_on_press {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export component TestCase inherits Window {
    width: 100px;
    height: 100px;
    in-out property <bool> overlay-enabled: true;
    out property <int> parent-downs;
    out property <int> parent-ups;
    out property <bool> clicked;
    out property <bool> canceled;
    out property <bool> child-pressed: child.pressed;
    out property <bool> child-hover: child.has-hover;

    TouchArea {
        pointer-event(event) => {
            if event.kind == PointerEventKind.down { root.parent-downs += 1; }
            if event.kind == PointerEventKind.up { root.parent-ups += 1; }
        }
        clicked => { root.clicked = true; }

        child := TouchArea {
            enabled: root.overlay-enabled;
            pointer-event(event) => {
                if event.kind == PointerEventKind.down { root.overlay-enabled = false; }
                if event.kind == PointerEventKind.cancel { root.canceled = true; }
            }
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{LogicalPosition, platform::{PointerEventButton, WindowEvent}};

for outside in [false, true] {
    for button in [PointerEventButton::Left, PointerEventButton::Middle, PointerEventButton::Right] {
        let instance = TestCase::new().unwrap();
        let position = LogicalPosition::new(50., 50.);
        instance.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        assert_eq!(instance.get_parent_downs(), 1);
        assert!(instance.get_canceled());
        assert!(!instance.get_child_pressed());
        assert!(!instance.get_child_hover());
        let position = if outside { LogicalPosition::new(200., 50.) } else { position };
        instance.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        assert_eq!(instance.get_parent_ups(), 1);
        assert_eq!(instance.get_clicked(), button == PointerEventButton::Left && !outside);
        assert!(!instance.get_child_pressed());
        assert!(!instance.get_child_hover());
    }
}

Ok(())
}
}
// tests/cases/issues/issue_10321_tab_focus_flickable.slint
mod issues_issue_10321_tab_focus_flickable {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// cSpell: ignore backtab

export component TestCase inherits Window {
    width: 120px;
    height: 110px;

    out property <int> focused-index: -1;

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
// tests/cases/issues/issue_10923_popupwindow-reshow.slint
mod issues_issue_10923_popupwindow_reshow {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { Button } from "std-widgets.slint";

export component TestCase inherits Window {
    in property <int> foo: 0;
    in-out property <int> result;

    width: 100px;
    height: 100px;

    Button {
        text: "Show popup";

        clicked => popup.show();
    }

    popup := PopupWindow {
        width: rect.preferred-width;
        height: rect.preferred-height;

        rect := Rectangle {
            background: lightskyblue;

            VerticalLayout {
                if foo == 0: Button {
                    text: "Click for crash";

                    clicked => {
                        result+=1;
                        popup.show();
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
slint_testing::send_mouse_click(&instance, 50., 50.);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result(), 1);
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_result(), 2);

Ok(())
}
}
// tests/cases/issues/issue_12265_two_way_field_focus.slint
mod issues_issue_12265_two_way_field_focus {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Regression test for #12265: instantiating this in the interpreter (LSP live preview /
// slint-viewer) panicked with "binding was of the wrong type: ()".
//
// `data` is a struct property the parent sets, and `checked <=> data.<field>` two-way binds into
// it while `enabled: data.enabled` reads it. `data` is stored as a `Value`, whose default is `Void`
// rather than a `Data`; when its value was read before its binding had run, `data.enabled` came back
// `Void` and aborted when converted to `bool`. The fix initializes struct/array/enum properties to
// their type's default instead of `Void`.
//
// In #12265 the early read came from a std CheckBox's `if has-focus && enabled` focus border being
// evaluated during the TabWidget's layout. Here `changed enabled` reproduces the same early read
// without any widget: a ChangeTracker reads its property once at instantiation to record a baseline,
// so `enabled` (hence `data.enabled`) is read before `data`'s binding has run.

struct Data { a: bool, b: bool, enabled: bool }

component Field {
    in-out property <bool> checked;
    in property <bool> enabled <=> touch-area.enabled;
    changed enabled => { }
    touch-area := TouchArea { }
}

component Page {
    in-out property <Data> data;
    Field { checked <=> data.a; enabled: data.enabled; }
    Field { checked <=> data.b; enabled: data.enabled; }
}

export component TestCase inherits Window {
    width: 300px;
    height: 200px;
    in-out property <Data> model: { a: true, b: false, enabled: true };
    Page { data: model; }
    out property <bool> test: model.a && !model.b && model.enabled;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

Ok(())
}
}
// tests/cases/issues/issue_2598_listview_reuse_elem.slint
mod issues_issue_2598_listview_reuse_elem {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


import { ListView } from "std-widgets.slint";

export component  TestCase {
    height: 150px;
    width: 150px;
    in-out property <int> clicked;
    in-out property content-y <=> lv.content-y;
    in-out property <[int]> mod: [0,1,2,3,4,5,6,7,8,9];



    lv := ListView {
        for i in mod: Rectangle {
            height: 20px;
            property <int> internal_state: 1;
            TouchArea {
                clicked => {
                    root.clicked += internal_state * i;
                    internal_state += 10000;
                }
            }
        }
    }

    Text { text: clicked; }

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 50., 5.);
assert_eq!(instance.get_clicked(), 0);

slint_testing::send_mouse_click(&instance, 50., 25.);
assert_eq!(instance.get_clicked(), 1);
instance.set_clicked(0);

slint_testing::send_mouse_click(&instance, 50., 85.);
assert_eq!(instance.get_clicked(), 4);

instance.set_clicked(0);

let another_model = std::rc::Rc::new(slint::VecModel::<i32>::from(
    vec![10,11,12,13,14,15,16,17,18,19]));

instance.set_mod(slint::ModelRc::from(another_model.clone()));

slint_testing::send_mouse_click(&instance, 50., 5.);
assert_eq!(instance.get_clicked(), 10);

instance.set_clicked(0);

slint_testing::send_mouse_click(&instance, 50., 45.);
assert_eq!(instance.get_clicked(), 12);
instance.set_clicked(0);

slint_testing::send_mouse_click(&instance, 50., 85.);
assert_eq!(instance.get_clicked(), 14);


Ok(())
}
}
// tests/cases/issues/issue_4241_alias-const.slint
mod issues_issue_4241_alias_const {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0


export component SpinBoxBase {
    in-out property <int> value;
}


export component SpinBox {
    in-out property <int> value <=> i-base.value;
    i-base := SpinBoxBase {
        width: 100%;
    }
    TouchArea {
        clicked => {
            i-base.value += 1;
        }
    }
}


export component TestCase {
    width: 100px;
    height: 100px;
    trials:=SpinBox {
        value: 5;
        width: 100%;
        height: 100%;
    }
    t:=Text {
        text: "Value: "+ trials.value;
    }
    out property <string> val: t.text;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_val(), "Value: 5");
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_val(), "Value: 6");

Ok(())
}
}
// tests/cases/layout/issue_407_repeated_non_layout.slint
mod layout_issue_407_repeated_non_layout {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © Klarälvdalens Datakonsult AB, a KDAB Group company, info@kdab.com, author David Faure <david.faure@kdab.com>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A repeated (`if`/`for`) body must contribute its constraints like a static child
// does (#407) -- but a body that takes its size from its parent must not, or the
// parent's layout info would depend on the size the parent is given.

component ScrollView {
    out property <length> visible-width: 100px;
    out property <length> visible-height: 100px;
    in-out property <length> content-width;
    in-out property <length> content-height;
    in-out property <length> content-x;
    in-out property <length> content-y;
    Rectangle { @children }
}
// The type must be named `ListView` for the compiler to treat it as one.
component ListView inherits ScrollView { }

component Tab inherits Rectangle {
    in property <bool> selected;
    min-width: 32px;
    min-height: max(20px, t.min-height);
    if selected: Rectangle {
        width: 100%;
        height: 100%;
        background: #eeeeee;
    }
    HorizontalLayout {
        t := Text { text: "tab"; }
    }
}

export component TestCase inherits Window {
    width: 300px;
    height: 100px;
    Flickable {
        HorizontalLayout {
            padding: 1px;
            a := Tab { selected: true; }
            b := Tab { }
        }
    }

    // A repeated body that isn't a layout contributes like a static one does:
    // `plain` picks up the Text's implicit min-height, same as `ref-text`.
    plain := Rectangle {
        for blah in 1: Text { text: "foo"; }
    }
    ref-text := Text { text: "foo"; }

    // The same self-sizing rule without the Flickable/Tab machinery.
    self-sized := Rectangle {
        HorizontalLayout { Rectangle { height: 15px; } }
        for blah in 1: Rectangle { width: 100%; height: 100%; }
    }

    // The stretch factor propagates too, so a container whose only content is a
    // `Text` stops filling its layout cell, exactly as it does with a static one.
    VerticalLayout {
        repeated-container := Rectangle { if true: Text { text: "foo"; } }
        sibling := Rectangle { }
    }
    VerticalLayout {
        static-container := Rectangle { Text { text: "foo"; } }
        static-sibling := Rectangle { }
    }

    // Explicit constraints set on the repeated body's own root apply too.
    explicit := Rectangle {
        if true: Rectangle {
            min-width: 200px;
            preferred-height: 77px;
            max-height: 90px;
        }
    }

    // A repeater with no instance contributes nothing, and leaves no `max` behind.
    empty := Rectangle {
        if false: Rectangle { min-width: 200px; max-height: 90px; }
    }
    unconstrained := Rectangle { }

    // The merge folds every instance: the largest min wins, as for static siblings.
    several := Rectangle {
        for h in [10px, 30px, 20px]: Rectangle { min-height: h; min-width: h * 2; }
    }

    // ... and it follows the model and the condition, not just their initial value.
    in property <bool> cond: false;
    in property <[length]> heights: [30px];
    dynamic := Rectangle {
        if root.cond: Rectangle { min-height: 77px; }
        for h in root.heights: Rectangle { min-width: h; }
    }

    // Setting `x`/`y` keeps a repeated child out of its parent's layout info, as it
    // does for a static one. `demos/printerdemo_mcu` relies on it.
    opted-out := Rectangle {
        if true: Rectangle { x: 0; y: 0; min-width: 123px; }
        for i in 1: Rectangle { x: 0; y: 0; min-height: 123px; }
    }

    // A ListView materializes only the visible rows, so its repeater must not
    // constrain it: the constraint would change as the user scrolls. The rows of
    // the builtin ListView are viewport content, which is excluded anyway; this
    // one isn't backed by a Flickable (see issues/issue_11127_listview-no-flickable).
    lv := ListView {
        for entry in 100: Rectangle { height: 40px; min-width: entry * 3px; }
    }

    out property <bool> test: t-tabs && t-plain && t-self-sized && t-stretch && t-explicit
        && t-empty && t-listview && t-several && t-dynamic-start && t-opted-out;
    out property <bool> t-several: several.min-height == 30px && several.min-width == 60px;
    // The starting point of the click sequences below, which change `cond` and
    // `heights` and lay the window out again.
    out property <bool> t-dynamic-start: dynamic-min-height == 0px && dynamic-min-width == 30px;
    out property <length> dynamic-min-height: dynamic.min-height;
    out property <length> dynamic-min-width: dynamic.min-width;
    out property <bool> t-tabs: a.min-height == b.min-height && a.min-height > 1px;
    out property <bool> t-plain: plain.min-height == ref-text.min-height && plain.min-height > 1px;
    out property <bool> t-self-sized: self-sized.preferred-height == 15px;
    out property <bool> t-explicit: explicit.min-width == 200px && explicit.preferred-height == 77px
        && explicit.max-height == 90px;
    // `max-height` is the unbounded sentinel, ~3.4e38. Two of those are only equal to
    // within a rounding step, so compare its magnitude rather than the value.
    out property <bool> t-empty: empty.min-width == unconstrained.min-width
        && empty.max-height > 100000px;
    out property <bool> t-listview: lv.min-width == 0px;
    out property <bool> t-opted-out: opted-out.min-width == unconstrained.min-width
        && opted-out.min-height == unconstrained.min-height;
    out property <bool> t-stretch: repeated-container.height == static-container.height
        && repeated-container.height == ref-text.min-height
        && sibling.height == static-sibling.height
        && sibling.height > repeated-container.height;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_t_tabs());
assert!(instance.get_t_plain());
assert!(instance.get_t_self_sized());
assert!(instance.get_t_stretch());
assert!(instance.get_t_explicit());
assert!(instance.get_t_empty());
assert!(instance.get_t_listview());
assert!(instance.get_t_several());
assert!(instance.get_t_dynamic_start());
assert!(instance.get_t_opted_out());
assert!(instance.get_test());
// The merge follows the condition and the model; a click lays the window out again.
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_dynamic_min_height(), 0.);
assert_eq!(instance.get_dynamic_min_width(), 30.);
instance.set_cond(true);
instance.set_heights(slint::ModelRc::new(slint::VecModel::from(vec![99.])));
slint_testing::send_mouse_click(&instance, 5., 5.);
assert_eq!(instance.get_dynamic_min_height(), 77.);
assert_eq!(instance.get_dynamic_min_width(), 99.);

Ok(())
}
}
// tests/cases/models/dirty_model.slint
mod models_dirty_model {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Test that having the model being dirty doesn't re-create items
// Only actually changing the model does.
// A row changing while the model is dirty still updates its item,
// and doesn't keep the old items when the model changes.

export component TestCase inherits Window {
    width: 100phx;
    height: 10phx;
    property <{xx: int, model :[string]}> model: { model: ["AA", "BB"] };
    in-out property <string> result ;
    out property <string> clicked-row;
    public function mark_dirty() {
        model.xx += 1;
    }
    public function mark_dirty_and_change_row() {
        model.xx += 1;
        model.model[0] = "DD";
    }
    public function change() {
        model.model = ["CC"];
    }
    property <[string]> list-a: ["P1", "P2"];
    property <[string]> list-b: ["Q1", "Q2"];
    public function show_list_a() {
        model.model = list-a;
    }
    public function change_model_and_old_row() {
        model.model = list-b;
        list-a[0] = "R";
    }
    public function change_new_row() {
        list-b[1] = "Q3";
    }

    HorizontalLayout {
        Rectangle {}
        for m in model.model : TouchArea {
            init => {
                result += "Init '" + m + "' (" + model.xx + ")\n";
            }
            clicked => {
                clicked-row = m;
            }
        }
    }

}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_result(), "Init 'AA' (0)\nInit 'BB' (0)\n");
instance.set_result("".into());
slint_testing::send_mouse_click(&instance, 15., 5.);
instance.invoke_mark_dirty();
slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_result(), "");
slint_testing::send_mouse_click(&instance, 15., 5.);
instance.invoke_change();
slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_result(), "Init 'CC' (1)\n");
instance.set_result("".into());
instance.invoke_mark_dirty();
slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_result(), "");
slint_testing::send_mouse_click(&instance, 75., 5.);
assert_eq!(instance.get_clicked_row(), "CC");
instance.invoke_mark_dirty_and_change_row();
slint_testing::send_mouse_click(&instance, 75., 5.);
assert_eq!(instance.get_clicked_row(), "DD");
assert_eq!(instance.get_result(), "");
instance.invoke_show_list_a();
slint_testing::send_mouse_click(&instance, 85., 5.);
assert_eq!(instance.get_clicked_row(), "P2");
instance.invoke_change_model_and_old_row();
slint_testing::send_mouse_click(&instance, 50., 5.);
assert_eq!(instance.get_clicked_row(), "Q1");
slint_testing::send_mouse_click(&instance, 85., 5.);
assert_eq!(instance.get_clicked_row(), "Q2");
instance.invoke_change_new_row();
slint_testing::send_mouse_click(&instance, 85., 5.);
assert_eq!(instance.get_clicked_row(), "Q3");


Ok(())
}
}
// tests/cases/models/write_to_model.slint
mod models_write_to_model {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// C++ live preview: interpreted models don't write back
//ignore: cpp-live-preview

export component TestCase inherits Rectangle {
    width: 300phx;
    height: 300phx;
    in-out property<[{name: string, account: string, score: float}]> model: [
        {
            name: "Olivier",
            account: "ogoffart",
            score: 456,
        },
        {
            name: "Simon",
            account: "tronical",
            score: 789,
        }
    ];

    in-out property <int> clicked_score;

    for person[i] in model: TouchArea {
        y:0;
        x: i*10phx;
        width: 10phx;
        height: 10phx;
        property <int> score: person.score;
        clicked => {
            person.score += 1;
            person.score = person.score + 1;
            person.score += 1;
            clicked_score = self.score;
        }
    }

    callback manual_score_update(int, int);
    manual_score_update(i, val) => {
        model[i].score += val;
    }


}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::Model;
let instance = TestCase::new().unwrap();

slint_testing::send_mouse_click(&instance, 15., 5.);
assert_eq!(instance.get_clicked_score(), 792);

assert_eq!(instance.get_model().row_data(1).unwrap().2, 792.);
instance.invoke_manual_score_update(1, 100);
assert_eq!(instance.get_model().row_data(1).unwrap().2, 892.);

type ModelData = (slint::SharedString, slint::SharedString, f32);
let another_model = std::rc::Rc::new(slint::VecModel::<ModelData>::from(
    vec![
        ("a1".into(), "hello".into(), 111.),
        ("a2".into(), "cruel".into(), 222.),
        ("a3".into(), "world".into(), 333.),
    ]));

instance.set_model(slint::ModelRc::from(another_model.clone()));

slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_score(), 336);
assert_eq!(another_model.row_data(2).unwrap().2, 336.);

instance.invoke_manual_score_update(2, 100);
slint_testing::send_mouse_click(&instance, 25., 5.);
assert_eq!(instance.get_clicked_score(), 439);
assert_eq!(another_model.row_data(2).unwrap().2, 439.);
assert_eq!(another_model.row_data(2).unwrap().1, slint::SharedString::from("world"));

instance.invoke_manual_score_update(200, 100);
assert_eq!(another_model.row_count(), 3);

another_model.insert(1, ("new_a".into(), "inserted".into(), 444.));
slint_testing::send_mouse_click(&instance, 25., 5.);  // click on "a2"
assert_eq!(instance.get_clicked_score(), 222 + 3);
slint_testing::send_mouse_click(&instance, 15., 5.);  // click on "new_a"
assert_eq!(instance.get_clicked_score(), 444 + 3);

another_model.remove(2); // remove "a2"
slint_testing::send_mouse_click(&instance, 25., 5.);  // click on "a3"
assert_eq!(instance.get_clicked_score(), 439 + 3);



Ok(())
}
}
// tests/cases/popups/contextmenu_for.slint
mod popups_contextmenu_for {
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

export component TestCase inherits Window {
    in-out property <string> app_title: "Application";
    in property <bool> condition: true;
    in-out property <string> result;

    width: 700px;
    height: 700px;

    TouchArea {
        function button-str(btn: PointerEventButton) -> string {
            if btn == PointerEventButton.left { "Left" }
            else if btn == PointerEventButton.right { "Right" }
            else if btn == PointerEventButton.middle { "Middle" }
            else { "Unknown" }
        }
        pointer-event(event) => {
            if event.kind == PointerEventKind.down {
                result += "Down" + button-str(event.button);
            } else if event.kind == PointerEventKind.up {
                result += "Up" + button-str(event.button);
            }
        }
    }

    if condition :
    ContextMenuArea {
        Menu {
            MenuItem {
                title: "Entry1";
                activated => { debug("Entry1"); result += "Entry1"; }
            }
            Menu {
                title: "Entry2";
                MenuItem {
                    title: "New";
                    activated => { debug("New"); }
                }
                if true: Menu {
                    title: "Open";
                    MenuItem {
                        title: "Open 1";
                        activated => { debug("1"); }
                    }
                    MenuItem {
                        title: "Open 2";
                        activated => { debug("2"); }
                    }
                    MenuSeparator {}
                    for num in 45 : MenuItem {
                        title: "Open " + (num + 3);
                        activated => { debug(num+3); }
                    }
                    MenuSeparator {}
                }
                MenuItem {
                    title: "Save " + The_Global.filename;

                }
                if true: MenuSeparator {}
                MenuItem {
                    title: "Exit " + app_title;
                    activated => {
                        app_title = "Exited";
                    }
                }
                MenuItem {
                    property <physical-length> scale_factor: 25px;
                    title: "Scale factor " + scale_factor/1phx;
                    activated => {
                        xxx.show();
                    }
                }
            }
        }
    }

    xxx := PopupWindow {
        Text { text: "Hello"; }
    }


    out property <bool> test: true;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();
assert!(instance.get_test());

// right click to open the menu
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
// press on entry1
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "Entry1");

instance.set_result("".into());

// right click to open the menu
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
// press outside the menu should close it, without reaching the TouchArea
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(0.0, 0.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(0.0, 0.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "");

// a second button pressed and released meanwhile still leaves the first release blocked
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(0.0, 0.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(0.0, 0.0), button: PointerEventButton::Middle });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(0.0, 0.0), button: PointerEventButton::Middle });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(0.0, 0.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "DownMiddleUpMiddle");

Ok(())
}
}
// tests/cases/popups/contextmenu_subclass.slint
mod popups_contextmenu_subclass {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

component Probe inherits ContextMenuArea {
    in property <string> name;
    in-out property <string> result;
    Menu {
        MenuItem {
            title: "Entry " + root.name;
            activated => { result += root.name; }
        }
    }
}

// Two levels of inheritance: the Menu comes from the base of the base.
component DeepProbe inherits Probe {
    Rectangle { background: yellow; }
}

export component TestCase inherits Window {
    in-out property <string> result: probe.result + deep.result;
    width: 700px;
    height: 700px;
    probe := Probe {
        name: "P";
        x: 0;
        y: 0;
        width: 300px;
        height: 300px;
    }
    deep := DeepProbe {
        name: "D";
        x: 350px;
        y: 0;
        width: 300px;
        height: 300px;
    }

    out property <bool> test: true;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{platform::WindowEvent, platform::PointerEventButton, LogicalPosition};

let instance = TestCase::new().unwrap();
assert!(instance.get_test());

// right click to open the menu of the derived component
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(15.0, 15.0), button: PointerEventButton::Right });
// press on the entry
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(25.0, 25.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "P");

// same with the component that inherits the derived component
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(365.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(365.0, 15.0), button: PointerEventButton::Right });
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(375.0, 25.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(375.0, 25.0), button: PointerEventButton::Left });
assert_eq!(instance.get_result(), "PD");

Ok(())
}
}
// tests/cases/popups/popupwindow_anchor_subcomponent.slint
mod popups_popupwindow_anchor_subcomponent {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A popup declared in a component but anchored to a nested sub-component instance: the
// popup is the instance's only child (so, once the popup is lowered out, the instance is
// not inlined and stays a real sub-component). The popup's parent item then descends into
// that instance, while its `popup_id` and scope belong to the declaring component -- the
// two must be resolved separately. The popup's position also references the anchoring
// instance through `parent`.

component Slot inherits Rectangle {
    callback clicked;
    ta := TouchArea {
        clicked => {
            root.clicked();
        }
    }
}

component Widget inherits Rectangle {
    out property <bool> is-open <=> p.is-open;

    slot := Slot {
        x: 20px;
        y: 30px;
        width: 40px;
        height: 10px;

        clicked => {
            p.show();
        }

        p := PopupWindow {
            // `parent` is the `Slot` instance the popup is anchored to.
            x: parent.width;
            y: parent.height;
            width: 15px;
            height: 15px;
            close-policy: PopupClosePolicy.no-auto-close;

            TouchArea {
                clicked => {
                    p.close();
                }
            }
        }
    }
}

export component TestCase inherits Window {
    width: 100px;
    height: 100px;

    out property <bool> popup-open: w.is-open;

    w := Widget {
        width: 100px;
        height: 100px;
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(!instance.get_popup_open());
// Click the Slot (at 20,30 with size 40x10) to open the popup through its callback.
slint_testing::send_mouse_click(&instance, 40., 35.);
assert!(instance.get_popup_open());
// The popup is anchored to the Slot (at 20,30) and positioned at parent.width/parent.height (40,10),
// so its own touch area sits around (60+, 40+). Click it to close.
slint_testing::send_mouse_click(&instance, 67., 47.);
assert!(!instance.get_popup_open());
// And it can be opened again.
slint_testing::send_mouse_click(&instance, 40., 35.);
assert!(instance.get_popup_open());

Ok(())
}
}
// tests/cases/popups/popupwindow_close_policy.slint
mod popups_popupwindow_close_policy {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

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

    default-popup := PopupWindow {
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

    self-closing-popup := PopupWindow {
        close-policy: no-auto-close;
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

    close-from-outside := PopupWindow {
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

    close-click-outside := PopupWindow {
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

    // ISSUE #10089
    if true : TouchArea {
        x: 250px;
        y: 140px;
        width: 3px;
        height: 3px;
        clicked => {
            self-closing-popup.show();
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

// -- ISSUE #10089
instance.set_popup_created(false);
instance.set_click_count(0);
instance.set_popup_clicked(0);
slint_testing::send_mouse_click(&instance, 251., 141.);
assert_eq!(instance.get_click_count(), 0);
assert_eq!(instance.get_popup_created(), true);
assert_eq!(instance.get_popup_clicked(), 0);

// Click on the popup, should close it()
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 0);

// Subsequent click to verify that it was closed
slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_click_count(), 1);

Ok(())
}
}
// tests/cases/popups/popupwindow_global_state.slint
mod popups_popupwindow_global_state {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

export global PopupGlobal {
    in-out property <int> counter: 0;
}

export component TestCase {
    width: 300px;
    height: 300px;

    popup := PopupWindow {
        x: 10px;
        y: 10px;
        width: 30px;
        height: 30px;

        init => {
            PopupGlobal.counter += 1;
        }

        TouchArea {
            clicked => {
                PopupGlobal.counter += 10;
            }
        }
    }

    public function show-popup() {
        popup.show();
    }

    out property <int> popup-counter: PopupGlobal.counter;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();

assert_eq!(instance.get_popup_counter(), 0);
instance.invoke_show_popup();
assert_eq!(instance.get_popup_counter(), 1);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_popup_counter(), 11);

instance.invoke_show_popup();
assert_eq!(instance.get_popup_counter(), 12);

slint_testing::send_mouse_click(&instance, 15., 15.);
assert_eq!(instance.get_popup_counter(), 22);

Ok(())
}
}
// tests/cases/popups/popupwindow_is_open_derived.slint
mod popups_popupwindow_is_open_derived {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// A base and a derived component each read `is-open` of their own popup, both called `popup`.
// The two must stay separate properties.

component Base inherits Rectangle {
    out property <bool> base-open: popup.is-open;
    public function show-base() { popup.show(); }

    popup := PopupWindow {
        close-policy: no-auto-close;
        width: 40px;
        height: 40px;
        Rectangle { background: blue; }
    }
}

export component TestCase inherits Base {
    width: 300px;
    height: 300px;

    out property <bool> derived-open: popup.is-open;
    out property <bool> base-open-alias: self.base-open;
    public function show-derived() { popup.show(); }
    public function show-base-popup() { self.show-base(); }

    popup := PopupWindow {
        close-policy: no-auto-close;
        x: 100px;
        width: 40px;
        height: 40px;
        Rectangle { background: red; }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(!instance.get_derived_open());
assert!(!instance.get_base_open_alias());

instance.invoke_show_derived();
assert!(instance.get_derived_open());
assert!(!instance.get_base_open_alias());

instance.invoke_show_base_popup();
assert!(instance.get_base_open_alias());

Ok(())
}
}
// tests/cases/popups/popupwindow_size.slint
mod popups_popupwindow_size {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Check that the size of the popup window is correct when changing the size properties of the popup

import { Button, VerticalBox, HorizontalBox } from "std-widgets.slint";

export global Properties {
    in-out property <bool> popup-initialized: false;
    in-out property <length> popup-width: -1px;
    in-out property <length> popup-height: -1px;

    in-out property <bool> button-in-popup-pressed: false;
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
        width: 100px;
        height: 120px;

        changed width => {
            debug("Popup width changed");
            Properties.popup-width = self.width;
        }

        changed height => {
            debug("Popup height changed");
            Properties.popup-height = self.height;
        }

        close-policy: PopupClosePolicy.no-auto-close;

        init => {
            Properties.popup-initialized = true;
            Properties.popup-width = self.width;
            Properties.popup-height = self.height;
            debug("Popup initialized");
        }


        VerticalBox {
            padding: 9px;
            spacing: 6px;

            Button {
                text: "Change";

                clicked => {
                    debug(self.text);
                    Properties.button-in-popup-pressed = true;
                    popup.width += 10px;
                    popup.height += 12px;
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
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), -1.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), -1.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), false);

instance.invoke_show_popup();

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);

assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 100.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), 120.);

let window = instance.window();
let pressed_position = LogicalPosition::new(50., 40.);
window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left });
window.dispatch_event(platform::WindowEvent::PointerReleased { position: pressed_position, button: platform::PointerEventButton::Left });

assert_eq!(instance.global::<Properties<'_>>().get_popup_initialized(), true);
assert_eq!(instance.global::<Properties<'_>>().get_button_in_popup_pressed(), true);

window.dispatch_event(platform::WindowEvent::PointerPressed { position: pressed_position, button: platform::PointerEventButton::Left }); // To trigger recalculation
slint_testing::mock_elapsed_time(500);

assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 110.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), 132.);


Ok(())
}
}
// tests/cases/popups/popupwindow_size_preferred.slint
mod popups_popupwindow_size_preferred {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © Klarälvdalens Datakonsult AB, a KDAB Group company , info@kdab.com, author Robin Cramer <robin.cramer@kdab.com>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// Check that a popup whose content can shrink below its preferred size (for example wrapped text)
// is sized to its preferred size clamped to [min, max], and not just to its minimum size.
// This must hold both for a simulated (ChildWindow) popup and for a native (TopLevel) popup.

export global Properties {
    in-out property <length> popup-width: -1px;
    in-out property <length> popup-height: -1px;
}

export component TestCase {
    callback show_popup();
    show_popup => {
        popup.show();
    }

    width: 600px;
    height: 400px;

    popup := PopupWindow {
        close-policy: PopupClosePolicy.no-auto-close;

        changed width => {
            Properties.popup-width = self.width;
        }
        changed height => {
            Properties.popup-height = self.height;
        }
        init => {
            Properties.popup-width = self.width;
            Properties.popup-height = self.height;
        }

        // Shrinkable content: min < preferred < max, mimicking a wrapped Text whose
        // preferred (single-line) width is larger than its min (narrowest breakable) width.
        Rectangle {
            min-width: 50px;
            preferred-width: 150px;
            max-width: 300px;
            min-height: 40px;
            preferred-height: 80px;
            max-height: 300px;
        }
    }
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Simulated popup (PopupWindowLocation::ChildWindow)
use slint::*;

let instance = TestCase::new().unwrap();
let inner = slint_testing::WindowInner::from_pub(&instance.window());

instance.invoke_show_popup();

assert_eq!(inner.active_popups().len(), 1);
assert!(
    matches!(
        inner.active_popups().first().unwrap().location,
        slint_testing::PopupWindowLocation::ChildWindow(..)
    ),
    "The popup is expected to be a ChildWindow"
);

// The popup must be sized to its preferred size (150x80), not its minimum size (50x40).
assert_eq!(instance.global::<Properties<'_>>().get_popup_width(), 150.);
assert_eq!(instance.global::<Properties<'_>>().get_popup_height(), 80.);

Ok(())
}
}
// tests/cases/properties/animation_flickable_properties.slint
mod properties_animation_flickable_properties {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

// An `animate` declaration on `content-width`/`content-height` must not
// suppress the default content-size bindings of the Flickable.

export component TestCase inherits Window {
    width: window-width;
    height: 300phx;

    in-out property <length> window-width: 300phx;

    f := Flickable {
        animate content-width { duration: 100ms; }
        animate content-height { duration: 100ms; }

        Rectangle {
            background: red;
        }
    }

    out property <length> flickable-content-width: f.content-width;
    out property <bool> test: f.content-width == 300phx && f.content-height == 300phx;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
let instance = TestCase::new().unwrap();
assert!(instance.get_test());

instance.set_window_width(600.);
// the content-width is animated, so it should not have changed yet.
assert!(instance.get_test());

slint_testing::mock_elapsed_time(100);
assert!(!instance.get_test());
assert_eq!(instance.get_flickable_content_width(), 600.);

Ok(())
}
}
// tests/cases/widgets/scrollview.slint
mod widgets_scrollview {
use super::slint_testing;
use slint::ComponentHandle as _;
slint::slint! {
#[edition = "1.19"]
// Copyright © SixtyFPS GmbH <info@slint.dev>
// SPDX-License-Identifier: GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0

import { ScrollView } from "std-widgets.slint";
export component TestCase inherits Window {
    width: 100px;
    height: 100px;
    box := ScrollView {
        content-width: 500px;
        content-height: 500px;
    }

    callback scrolled <=> box.scrolled;
    in-out property <length> content-x <=> box.content-x;
    in-out property <length> content-y <=> box.content-y;
}


}
#[test] fn t0() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
use slint::{LogicalPosition, platform::WindowEvent};
use std::cell::RefCell;
use std::rc::Rc;

let instance = TestCase::new().unwrap();

let scrolled_emitted = Rc::new(RefCell::new(false));

instance.on_scrolled({
    let scrolled_emitted = scrolled_emitted.clone();
    move || {
    *scrolled_emitted.borrow_mut() = true;
}});

assert_eq!(*scrolled_emitted.borrow(), false);

// Pre-set the content offset so the slider sits in the middle of the groove. This avoids any buttons that the
// style might include in the slider.
instance.set_content_x(-200.0);
instance.set_content_y(-200.0);

let position = LogicalPosition::new(40.0, 95.0);

// Scroll horizontally by pressing on the handle
let button = slint::platform::PointerEventButton::Left;
instance.window().dispatch_event(WindowEvent::PointerPressed { position, button });

// then drag it
let position = LogicalPosition::new(55.0, 95.0);
instance.window().dispatch_event(WindowEvent::PointerMoved { position });

instance.window().dispatch_event(WindowEvent::PointerReleased { position, button });

assert_eq!(*scrolled_emitted.borrow(), true);
assert!(instance.get_content_x() != -200.0);
assert_eq!(instance.get_content_y(), -200.0);

let content_x_after_h = instance.get_content_x();

*scrolled_emitted.borrow_mut() = false;

// Scroll vertically by pressing on the handle
let position = LogicalPosition::new(95.0, 40.0);

let button = slint::platform::PointerEventButton::Left;
instance.window().dispatch_event(WindowEvent::PointerPressed { position, button });

// ...then drag it
let position = LogicalPosition::new(95.0, 55.0);
instance.window().dispatch_event(WindowEvent::PointerMoved { position });

instance.window().dispatch_event(WindowEvent::PointerReleased { position, button });
assert_eq!(*scrolled_emitted.borrow(), true);
assert_eq!(instance.get_content_x(), content_x_after_h);
assert!(instance.get_content_y() != -200.0);

*scrolled_emitted.borrow_mut() = false;

Ok(())
}
#[test] fn t1() -> std::result::Result<(), std::boxed::Box<dyn std::error::Error>> {
slint_testing::init();
// Panning the content: touch pans, mouse dragging doesn't (mouse-drag-pan-enabled defaults to false)
use slint::{LogicalPosition, platform::{WindowEvent, PointerEventButton}};
use slint_testing::{InternalEvent, LogicalPoint, TouchPhase};

const DISTANCE_THRESHOLD: f32 = 8.;
let instance = TestCase::new().unwrap();

// Drag the content with the mouse
instance.window().dispatch_event(WindowEvent::PointerPressed { position: LogicalPosition::new(50.0, 50.0), button: PointerEventButton::Left });
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(50.0, 50.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerMoved { position: LogicalPosition::new(20.0, 30.0) });
slint_testing::mock_elapsed_time(16);
instance.window().dispatch_event(WindowEvent::PointerReleased { position: LogicalPosition::new(20.0, 30.0), button: PointerEventButton::Left });
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_x(), 0.);
assert_eq!(instance.get_content_y(), 0.);

// Drag the content with a finger
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 3, position: LogicalPoint::new(50.0, 50.0), phase: TouchPhase::Started, event_time: None, history: Default::default() }));
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 3, position: LogicalPoint::new(50.0, 50.0), phase: TouchPhase::Moved, event_time: None, history: Default::default() }));
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 3, position: LogicalPoint::new(20.0, 30.0), phase: TouchPhase::Moved, event_time: None, history: Default::default() }));
assert_eq!(instance.get_content_x(), -30. + DISTANCE_THRESHOLD);
assert_eq!(instance.get_content_y(), -20. + DISTANCE_THRESHOLD);
// Release long after the last move so no fling animation starts
slint_testing::mock_elapsed_time(1000);
instance.window().dispatch_event(WindowEvent::internal(InternalEvent::Touch { id: 3, position: LogicalPoint::new(20.0, 30.0), phase: TouchPhase::Ended, event_time: None, history: Default::default() }));
slint_testing::mock_elapsed_time(1000);
assert_eq!(instance.get_content_x(), -30. + DISTANCE_THRESHOLD);
assert_eq!(instance.get_content_y(), -20. + DISTANCE_THRESHOLD);

Ok(())
}
}
